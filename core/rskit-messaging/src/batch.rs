//! Batch producer that buffers messages and flushes by size or interval.

use std::sync::Arc;
use std::time::Duration;

use rskit_errors::{AppError, AppResult, ErrorCode};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior};

use crate::message::Message;
use crate::traits::MessageProducer;

/// Upper bound on queued calls; senders wait beyond it.
const MAX_PENDING_COMMANDS: usize = 1024;

/// Configuration for [`BatchProducer`].
#[derive(Debug, Clone)]
pub struct BatchConfig {
    /// Maximum number of messages before a flush is triggered.
    pub max_size: usize,
    /// Maximum time between automatic flushes.
    pub max_wait: Duration,
    /// Maximum byte budget per batch (reserved for specialized implementations; not enforced in the generic `BatchProducer`).
    pub max_bytes: Option<u64>,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            max_size: 100,
            max_wait: Duration::from_secs(5),
            max_bytes: None,
        }
    }
}

impl BatchConfig {
    /// Validate batch bounds before spawning background flush tasks.
    pub fn validate(&self) -> AppResult<()> {
        if self.max_size == 0 {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "batch max_size must be greater than zero",
            ));
        }
        if self.max_wait.is_zero() {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "batch max_wait must be greater than zero",
            ));
        }
        Ok(())
    }
}

/// A producer that buffers messages and sends them in batches.
///
/// Flushing occurs when:
/// - The buffer reaches [`BatchConfig::max_size`] messages.
/// - The [`BatchConfig::max_wait`] interval elapses.
/// - [`BatchProducer::flush`] or [`BatchProducer::close`] is called.
///
/// A single background task owns the buffer, so batches keep send order. A batch that fails to send stays buffered and is retried; delivery is therefore at-least-once. While a full buffer cannot be flushed, [`BatchProducer::send`] returns the flush error. Dropping the producer attempts a final flush.
pub struct BatchProducer<T: Send + Sync + Clone + 'static> {
    commands: mpsc::Sender<Command<T>>,
}

type Reply = oneshot::Sender<AppResult<()>>;

enum Command<T> {
    Send(Message<T>, Reply),
    Flush(Reply),
    Close(Reply),
}

impl<T: Send + Sync + Clone + 'static> BatchProducer<T> {
    /// Create a new batch producer and spawn the task that owns its buffer.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorCode::InvalidInput`] when [`BatchConfig::max_size`] is zero
    /// or [`BatchConfig::max_wait`] is zero.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new(
        producer: Arc<dyn MessageProducer<T>>,
        _topic: String,
        config: BatchConfig,
    ) -> AppResult<Self> {
        config.validate()?;
        let BatchConfig {
            max_size, max_wait, ..
        } = config;
        let (commands, receiver) = mpsc::channel(max_size.min(MAX_PENDING_COMMANDS));
        let actor = Actor {
            producer,
            buffer: Vec::new(),
            max_size,
            closing: false,
        };
        tokio::spawn(actor.run(receiver, max_wait));
        Ok(Self { commands })
    }

    /// Buffer a message, flushing if `max_size` is reached.
    ///
    /// `Ok` means the message was accepted and will be retried until it is sent.
    ///
    /// # Errors
    ///
    /// Returns an error when the producer is closed, or when the buffer is full and cannot be flushed.
    pub async fn send(&self, msg: Message<T>) -> AppResult<()> {
        self.request(|reply| Command::Send(msg, reply))
            .await
            .unwrap_or_else(|| Err(closed()))
    }

    /// Flush all buffered messages to the underlying producer. Messages stay buffered if it fails.
    pub async fn flush(&self) -> AppResult<()> {
        self.request(Command::Flush).await.unwrap_or(Ok(()))
    }

    /// Stop accepting messages and flush the rest.
    ///
    /// # Errors
    ///
    /// Returns the flush error and keeps the undelivered messages; call `close` again to retry.
    pub async fn close(&self) -> AppResult<()> {
        self.request(Command::Close).await.unwrap_or(Ok(()))
    }

    /// `None` when the task has already exited after a successful close.
    async fn request(&self, command: impl FnOnce(Reply) -> Command<T>) -> Option<AppResult<()>> {
        let (reply, response) = oneshot::channel();
        self.commands.send(command(reply)).await.ok()?;
        response.await.ok()
    }
}

fn closed() -> AppError {
    AppError::new(ErrorCode::Conflict, "batch producer is closed")
}

struct Actor<T: Send + Sync + Clone + 'static> {
    producer: Arc<dyn MessageProducer<T>>,
    buffer: Vec<Message<T>>,
    max_size: usize,
    closing: bool,
}

impl<T: Send + Sync + Clone + 'static> Actor<T> {
    async fn run(mut self, mut commands: mpsc::Receiver<Command<T>>, max_wait: Duration) {
        let mut interval = tokio::time::interval_at(Instant::now() + max_wait, max_wait);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(Command::Send(msg, reply)) => {
                        let _ = reply.send(self.accept(msg).await);
                    }
                    Some(Command::Flush(reply)) => {
                        let _ = reply.send(self.flush().await);
                    }
                    Some(Command::Close(reply)) => {
                        self.closing = true;
                        let result = self.flush().await;
                        let flushed = result.is_ok();
                        let _ = reply.send(result);
                        if flushed {
                            return;
                        }
                    }
                    None => break,
                },
                _ = interval.tick() => {
                    if let Err(error) = self.flush().await {
                        ::tracing::warn!(%error, pending = self.buffer.len(), "batch flush failed; will retry");
                    }
                }
            }
        }
        if let Err(error) = self.flush().await {
            ::tracing::error!(%error, lost = self.buffer.len(), "batch producer dropped with undelivered messages");
        }
    }

    async fn accept(&mut self, msg: Message<T>) -> AppResult<()> {
        if self.closing {
            return Err(closed());
        }
        if self.buffer.len() >= self.max_size {
            self.flush().await?;
        }
        self.buffer.push(msg);
        if self.buffer.len() >= self.max_size
            && let Err(error) = self.flush().await
        {
            ::tracing::warn!(%error, pending = self.buffer.len(), "batch flush failed; will retry");
        }
        Ok(())
    }

    async fn flush(&mut self) -> AppResult<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.producer.send_batch(self.buffer.clone()).await?;
        self.buffer.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    /// Producer that records every message sent through it.
    struct RecordingProducer<T: Clone + Send + Sync + 'static> {
        sent: Arc<tokio::sync::Mutex<Vec<Message<T>>>>,
    }

    impl<T: Clone + Send + Sync + 'static> RecordingProducer<T> {
        fn new() -> (Self, Arc<tokio::sync::Mutex<Vec<Message<T>>>>) {
            let sent = Arc::new(tokio::sync::Mutex::new(Vec::new()));
            (Self { sent: sent.clone() }, sent)
        }
    }

    #[async_trait]
    impl<T: Clone + Send + Sync + 'static> MessageProducer<T> for RecordingProducer<T> {
        async fn send(&self, msg: Message<T>) -> AppResult<()> {
            self.sent.lock().await.push(msg);
            Ok(())
        }

        async fn send_batch(&self, msgs: Vec<Message<T>>) -> AppResult<()> {
            self.sent.lock().await.extend(msgs);
            Ok(())
        }

        async fn flush(&self, _timeout: Duration) -> AppResult<()> {
            Ok(())
        }
    }

    type Sent = Arc<tokio::sync::Mutex<Vec<Message<String>>>>;

    /// Producer whose first `failures` batches fail.
    struct FlakyProducer {
        failures: std::sync::atomic::AtomicUsize,
        sent: Sent,
    }

    impl FlakyProducer {
        fn failing(times: usize) -> (Arc<Self>, Sent) {
            let sent = Sent::default();
            let producer = Self {
                failures: std::sync::atomic::AtomicUsize::new(times),
                sent: sent.clone(),
            };
            (Arc::new(producer), sent)
        }
    }

    #[async_trait]
    impl MessageProducer<String> for FlakyProducer {
        async fn send(&self, msg: Message<String>) -> AppResult<()> {
            self.send_batch(vec![msg]).await
        }

        async fn send_batch(&self, msgs: Vec<Message<String>>) -> AppResult<()> {
            use std::sync::atomic::Ordering;
            if self
                .failures
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(AppError::service_unavailable("broker"));
            }
            self.sent.lock().await.extend(msgs);
            Ok(())
        }

        async fn flush(&self, _timeout: Duration) -> AppResult<()> {
            Ok(())
        }
    }

    fn batch_of(producer: Arc<FlakyProducer>, max_size: usize) -> BatchProducer<String> {
        BatchProducer::new(
            producer,
            "topic".to_string(),
            BatchConfig {
                max_size,
                max_wait: Duration::from_secs(1),
                max_bytes: None,
            },
        )
        .unwrap()
    }

    async fn payloads(sent: &tokio::sync::Mutex<Vec<Message<String>>>) -> Vec<String> {
        sent.lock()
            .await
            .iter()
            .map(|m| m.payload.clone())
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn failed_periodic_flush_is_retried_in_order() {
        let (producer, sent) = FlakyProducer::failing(1);
        let batch = batch_of(producer, 10);
        batch
            .send(Message::new("topic", "a".to_string()))
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(1500)).await;
        batch
            .send(Message::new("topic", "b".to_string()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;

        assert_eq!(payloads(&sent).await, ["a", "b"]);
        batch.close().await.unwrap();
    }

    #[tokio::test]
    async fn failed_close_keeps_messages_and_refuses_new_ones() {
        let (producer, sent) = FlakyProducer::failing(1);
        let batch = batch_of(producer, 10);
        batch
            .send(Message::new("topic", "a".to_string()))
            .await
            .unwrap();

        batch.close().await.unwrap_err();
        batch
            .send(Message::new("topic", "late".to_string()))
            .await
            .unwrap_err();
        batch.close().await.unwrap();

        assert_eq!(payloads(&sent).await, ["a"]);
    }

    #[tokio::test]
    async fn full_buffer_rejects_sends_while_flushing_fails() {
        let (producer, sent) = FlakyProducer::failing(2);
        let batch = batch_of(producer, 1);
        batch
            .send(Message::new("topic", "a".to_string()))
            .await
            .unwrap();

        batch
            .send(Message::new("topic", "b".to_string()))
            .await
            .unwrap_err();
        batch.flush().await.unwrap();

        assert_eq!(payloads(&sent).await, ["a"]);
    }

    #[tokio::test]
    async fn batch_flush_on_size() {
        let (producer, sent) = RecordingProducer::<String>::new();
        let batch = BatchProducer::new(
            Arc::new(producer),
            "topic".to_string(),
            BatchConfig {
                max_size: 3,
                max_wait: Duration::from_mins(1),
                max_bytes: None,
            },
        )
        .unwrap();

        batch
            .send(Message::new("topic", "a".to_string()))
            .await
            .unwrap();
        batch
            .send(Message::new("topic", "b".to_string()))
            .await
            .unwrap();
        assert_eq!(sent.lock().await.len(), 0);

        // Third message should trigger a size-based flush.
        batch
            .send(Message::new("topic", "c".to_string()))
            .await
            .unwrap();
        assert_eq!(sent.lock().await.len(), 3);

        batch.close().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn batch_flush_on_time() {
        let (producer, sent) = RecordingProducer::<String>::new();
        let config = BatchConfig {
            max_size: 100,
            max_wait: Duration::from_millis(100),
            max_bytes: None,
        };
        let batch = BatchProducer::new(Arc::new(producer), "topic".to_string(), config).unwrap();
        tokio::task::yield_now().await;

        batch
            .send(Message::new("topic", "a".to_string()))
            .await
            .unwrap();
        batch
            .send(Message::new("topic", "b".to_string()))
            .await
            .unwrap();
        assert_eq!(sent.lock().await.len(), 0);

        tokio::time::advance(Duration::from_millis(101)).await;
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;

        assert_eq!(sent.lock().await.len(), 2);
        batch.close().await.unwrap();
    }

    #[tokio::test]
    async fn batch_flush_on_close() {
        let (producer, sent) = RecordingProducer::<String>::new();
        let batch = BatchProducer::new(
            Arc::new(producer),
            "topic".to_string(),
            BatchConfig {
                max_size: 100,
                max_wait: Duration::from_mins(1),
                max_bytes: None,
            },
        )
        .unwrap();

        batch
            .send(Message::new("topic", "a".to_string()))
            .await
            .unwrap();
        batch
            .send(Message::new("topic", "b".to_string()))
            .await
            .unwrap();
        assert_eq!(sent.lock().await.len(), 0);

        batch.close().await.unwrap();
        assert_eq!(sent.lock().await.len(), 2);
    }

    #[test]
    fn batch_config_rejects_unbounded_zero_values() {
        assert!(
            BatchConfig {
                max_size: 0,
                ..BatchConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            BatchConfig {
                max_wait: Duration::ZERO,
                ..BatchConfig::default()
            }
            .validate()
            .is_err()
        );
    }
}
