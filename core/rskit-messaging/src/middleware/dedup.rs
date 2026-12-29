//! Message deduplication middleware based on the `message-id` header.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use rskit_errors::AppResult;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::handler::{HandlerMiddleware, MessageHandler};
use crate::message::Message;

/// Configuration for the deduplication middleware.
#[derive(Debug, Clone)]
pub struct DedupConfig {
    /// Maximum number of handled message IDs to remember.
    pub window_size: usize,
    /// How long a handled ID is remembered.
    pub ttl: Duration,
}

impl Default for DedupConfig {
    fn default() -> Self {
        Self {
            window_size: 10_000,
            ttl: Duration::from_mins(5),
        }
    }
}

/// Create a deduplication middleware.
///
/// An ID carried in the `message-id` header is remembered once the message is handled successfully, and later duplicates within the TTL window are dropped. A duplicate of a message still being handled waits for that outcome. A failed or cancelled handling is forgotten, so redelivery is processed. Messages without the header are always forwarded.
pub fn dedup<T: Send + Sync + 'static>(config: DedupConfig) -> impl HandlerMiddleware<T> {
    DedupMiddleware {
        config,
        seen: Arc::new(Mutex::new(HashMap::new())),
    }
}

type Seen = Arc<Mutex<HashMap<String, Tracked>>>;

enum Tracked {
    /// Resolves (by the sender dropping) when handling finishes either way.
    InFlight(watch::Receiver<()>),
    Done(Instant),
}

struct DedupMiddleware {
    config: DedupConfig,
    seen: Seen,
}

impl<T: Send + Sync + 'static> HandlerMiddleware<T> for DedupMiddleware {
    fn wrap(&self, next: Arc<dyn MessageHandler<T>>) -> Arc<dyn MessageHandler<T>> {
        Arc::new(DedupHandler {
            config: self.config.clone(),
            seen: self.seen.clone(),
            next,
        })
    }
}

/// Ownership of an in-flight ID; dropping it without [`Claim::complete`] forgets the ID.
struct Claim {
    seen: Seen,
    id: Option<String>,
    _finished: watch::Sender<()>,
}

impl Claim {
    fn complete(mut self, window_size: usize) {
        let Some(id) = self.id.take() else { return };
        let mut seen = self.seen.lock();
        seen.remove(&id);
        let mut done: Vec<(Instant, String)> = seen
            .iter()
            .filter_map(|(id, tracked)| match tracked {
                Tracked::Done(at) => Some((*at, id.clone())),
                Tracked::InFlight(_) => None,
            })
            .collect();
        if done.len() >= window_size {
            done.sort_unstable();
            let excess = done.len() + 1 - window_size;
            for (_, oldest) in done.into_iter().take(excess) {
                seen.remove(&oldest);
            }
        }
        seen.insert(id, Tracked::Done(Instant::now()));
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.seen.lock().remove(&id);
        }
    }
}

enum Admission {
    Owned(Claim),
    Pending(watch::Receiver<()>),
    Duplicate,
}

struct DedupHandler<T: Send + Sync + 'static> {
    config: DedupConfig,
    seen: Seen,
    next: Arc<dyn MessageHandler<T>>,
}

impl<T: Send + Sync + 'static> DedupHandler<T> {
    fn admit(&self, id: &str) -> Admission {
        let mut seen = self.seen.lock();
        let now = Instant::now();
        seen.retain(|_, tracked| match tracked {
            Tracked::Done(at) => now.duration_since(*at) < self.config.ttl,
            Tracked::InFlight(_) => true,
        });
        let admission = match seen.get(id) {
            Some(Tracked::Done(_)) => Admission::Duplicate,
            Some(Tracked::InFlight(finished)) => Admission::Pending(finished.clone()),
            None => {
                let (sender, finished) = watch::channel(());
                seen.insert(id.to_owned(), Tracked::InFlight(finished));
                Admission::Owned(Claim {
                    seen: Arc::clone(&self.seen),
                    id: Some(id.to_owned()),
                    _finished: sender,
                })
            }
        };
        drop(seen);
        admission
    }
}

#[async_trait]
impl<T: Send + Sync + 'static> MessageHandler<T> for DedupHandler<T> {
    async fn handle(&self, msg: Message<T>) -> AppResult<()> {
        let Some(id) = msg.headers.get("message-id").cloned() else {
            return self.next.handle(msg).await;
        };
        let claim = loop {
            match self.admit(&id) {
                Admission::Owned(claim) => break claim,
                Admission::Pending(mut finished) => {
                    // The owner never sends; `changed` returns once it drops the sender.
                    let _ = finished.changed().await;
                }
                Admission::Duplicate => {
                    ::tracing::debug!(message_id = %id, "duplicate message skipped");
                    return Ok(());
                }
            }
        };
        let result = self.next.handle(msg).await;
        if result.is_ok() {
            claim.complete(self.config.window_size);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::handler::{FnHandler, chain_handlers};

    fn counting_handler(counter: &Arc<AtomicU32>) -> Arc<dyn MessageHandler<String>> {
        let c = counter.clone();
        Arc::new(FnHandler::new(move |_msg: Message<String>| {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }))
    }

    fn fail_first(
        counter: &Arc<AtomicU32>,
        release: &Arc<tokio::sync::Notify>,
    ) -> Arc<dyn MessageHandler<String>> {
        let (c, release) = (counter.clone(), release.clone());
        chain_handlers(
            Arc::new(FnHandler::new(move |_msg: Message<String>| {
                let (c, release) = (c.clone(), release.clone());
                async move {
                    if c.fetch_add(1, Ordering::SeqCst) == 0 {
                        release.notified().await;
                        return Err(rskit_errors::AppError::service_unavailable("store"));
                    }
                    Ok(())
                }
            })),
            &[Arc::new(dedup(DedupConfig::default())) as Arc<dyn HandlerMiddleware<String>>],
        )
    }

    fn with_id(body: &str) -> Message<String> {
        Message::new("t", body.to_string()).with_header("message-id", "id-1")
    }

    #[tokio::test]
    async fn redelivery_after_a_failure_is_processed() {
        let counter = Arc::new(AtomicU32::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        release.notify_one();
        let handler = fail_first(&counter, &release);

        handler.handle(with_id("a")).await.unwrap_err();
        handler.handle(with_id("a")).await.unwrap();
        handler.handle(with_id("a")).await.unwrap();

        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_duplicate_waits_for_the_first_outcome() {
        let counter = Arc::new(AtomicU32::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        let handler = fail_first(&counter, &release);

        let first = tokio::spawn({
            let handler = handler.clone();
            async move { handler.handle(with_id("a")).await }
        });
        tokio::task::yield_now().await;
        let second = tokio::spawn({
            let handler = handler.clone();
            async move { handler.handle(with_id("a")).await }
        });
        tokio::task::yield_now().await;
        assert!(
            !second.is_finished(),
            "a duplicate must not be acknowledged early"
        );

        release.notify_one();
        first.await.unwrap().unwrap_err();
        second.await.unwrap().unwrap();
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn duplicate_message_is_skipped() {
        let counter = Arc::new(AtomicU32::new(0));
        let mw = DedupMiddleware {
            config: DedupConfig::default(),
            seen: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        };
        let handler = chain_handlers(
            counting_handler(&counter),
            &[Arc::new(mw) as Arc<dyn HandlerMiddleware<String>>],
        );

        let msg1 = Message::new("t", "a".to_string()).with_header("message-id", "id-1");
        let msg2 = Message::new("t", "b".to_string()).with_header("message-id", "id-1");

        handler.handle(msg1).await.unwrap();
        handler.handle(msg2).await.unwrap();

        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn different_ids_are_processed() {
        let counter = Arc::new(AtomicU32::new(0));
        let mw = DedupMiddleware {
            config: DedupConfig::default(),
            seen: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        };
        let handler = chain_handlers(
            counting_handler(&counter),
            &[Arc::new(mw) as Arc<dyn HandlerMiddleware<String>>],
        );

        let msg1 = Message::new("t", "a".to_string()).with_header("message-id", "id-1");
        let msg2 = Message::new("t", "b".to_string()).with_header("message-id", "id-2");

        handler.handle(msg1).await.unwrap();
        handler.handle(msg2).await.unwrap();

        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn messages_without_id_always_processed() {
        let counter = Arc::new(AtomicU32::new(0));
        let mw = DedupMiddleware {
            config: DedupConfig::default(),
            seen: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        };
        let handler = chain_handlers(
            counting_handler(&counter),
            &[Arc::new(mw) as Arc<dyn HandlerMiddleware<String>>],
        );

        let msg1 = Message::new("t", "a".to_string());
        let msg2 = Message::new("t", "b".to_string());

        handler.handle(msg1).await.unwrap();
        handler.handle(msg2).await.unwrap();

        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn window_size_evicts_oldest() {
        let counter = Arc::new(AtomicU32::new(0));
        let mw = DedupMiddleware {
            config: DedupConfig {
                window_size: 2,
                ttl: Duration::from_mins(5),
            },
            seen: Arc::new(parking_lot::Mutex::new(HashMap::new())),
        };
        let handler = chain_handlers(
            counting_handler(&counter),
            &[Arc::new(mw) as Arc<dyn HandlerMiddleware<String>>],
        );

        // Fill window with id-1 and id-2.
        handler
            .handle(Message::new("t", "a".to_string()).with_header("message-id", "id-1"))
            .await
            .unwrap();
        handler
            .handle(Message::new("t", "b".to_string()).with_header("message-id", "id-2"))
            .await
            .unwrap();

        // id-3 should evict id-1 (the oldest).
        handler
            .handle(Message::new("t", "c".to_string()).with_header("message-id", "id-3"))
            .await
            .unwrap();

        // id-1 should now be accepted again because it was evicted.
        handler
            .handle(Message::new("t", "d".to_string()).with_header("message-id", "id-1"))
            .await
            .unwrap();

        assert_eq!(counter.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn public_dedup_constructor_tracks_duplicates() {
        let counter = Arc::new(AtomicU32::new(0));
        let handler = chain_handlers(
            counting_handler(&counter),
            &[Arc::new(dedup(DedupConfig {
                window_size: 1,
                ttl: Duration::from_millis(1),
            })) as Arc<dyn HandlerMiddleware<String>>],
        );

        handler
            .handle(Message::new("t", "a".to_string()).with_header("message-id", "id-1"))
            .await
            .unwrap();
        handler
            .handle(Message::new("t", "b".to_string()).with_header("message-id", "id-1"))
            .await
            .unwrap();

        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }
}
