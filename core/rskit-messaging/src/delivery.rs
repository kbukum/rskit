//! Shared ownership of the tasks that forward broker delivery streams into a consumer.

use std::fmt::Display;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::{Stream, StreamExt};
use parking_lot::Mutex;
use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_stream::SpawnedTask;
use tokio::sync::{mpsc, watch};

use crate::message::Message;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// A bounded buffer fed by forwarding tasks it owns, for broker adapters that receive through streams.
///
/// Forwarding applies backpressure when the buffer is full. Dropping the buffer aborts its tasks.
pub struct DeliveryBuffer<T: Send + 'static> {
    broker: &'static str,
    sender: mpsc::Sender<Message<T>>,
    receiver: tokio::sync::Mutex<mpsc::Receiver<Message<T>>>,
    live: Arc<watch::Sender<usize>>,
    subscribed: AtomicBool,
    tasks: Mutex<Vec<SpawnedTask>>,
}

/// Counts a forwarding task as live until it is dropped, however the task ends.
struct Live(Arc<watch::Sender<usize>>);

impl Live {
    fn register(count: &Arc<watch::Sender<usize>>) -> Self {
        count.send_modify(|live| *live += 1);
        Self(Arc::clone(count))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.send_modify(|live| *live -= 1);
    }
}

impl<T: Send + 'static> DeliveryBuffer<T> {
    /// Create a buffer holding up to `capacity` messages (at least one). `broker` names it in errors.
    #[must_use]
    pub fn new(broker: &'static str, capacity: usize) -> Self {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        Self {
            broker,
            sender,
            receiver: tokio::sync::Mutex::new(receiver),
            live: Arc::new(watch::Sender::new(0)),
            subscribed: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
        }
    }

    /// Forward `deliveries` from `source` into the buffer until the stream ends or yields an error, or the buffer is closed.
    ///
    /// Must be called within a Tokio runtime.
    pub fn forward<S, E>(&self, source: impl Into<String>, deliveries: S)
    where
        S: Stream<Item = Result<Message<T>, E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        let source = source.into();
        let broker = self.broker;
        let sender = self.sender.clone();
        let live = Live::register(&self.live);
        let task = SpawnedTask::spawn(move |cancel| async move {
            let _live = live;
            let mut deliveries = std::pin::pin!(deliveries);
            let forward = async {
                while let Some(delivery) = deliveries.next().await {
                    match delivery {
                        Ok(message) => {
                            if sender.send(message).await.is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            ::tracing::warn!(broker, %source, %error, "consumer stream failed");
                            return;
                        }
                    }
                }
                ::tracing::warn!(broker, %source, "consumer stream ended");
            };
            tokio::select! {
                () = cancel.cancelled() => {}
                () = forward => {}
            }
        });
        self.tasks.lock().push(task);
        self.subscribed.store(true, Ordering::SeqCst);
    }

    /// Receive the next buffered message, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorCode::InvalidInput`] for a zero timeout, [`ErrorCode::Timeout`] when nothing arrives in time, and [`ErrorCode::ExternalService`] once every forwarding task has ended and the buffer is drained.
    #[allow(clippy::significant_drop_tightening)]
    pub async fn recv(&self, timeout: Duration) -> AppResult<Message<T>> {
        if timeout.is_zero() {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                format!("{} receive timeout must be greater than zero", self.broker),
            ));
        }
        let closed = || {
            AppError::new(
                ErrorCode::ExternalService,
                format!("{} consumer stream closed", self.broker),
            )
        };
        tokio::time::timeout(timeout, async {
            let mut live = self.live.subscribe();
            let mut receiver = self.receiver.lock().await;
            loop {
                let ended =
                    self.subscribed.load(Ordering::SeqCst) && *live.borrow_and_update() == 0;
                if ended && receiver.is_empty() {
                    return Err(closed());
                }
                tokio::select! {
                    message = receiver.recv() => return message.ok_or_else(closed),
                    // The sender lives in `self`, so this only wakes on a change.
                    _ = live.changed() => {}
                }
            }
        })
        .await
        .map_err(|error| AppError::timeout(format!("{} receive", self.broker)).with_cause(error))?
    }

    /// Stop forwarding and wait for the tasks to finish. Buffered messages can still be received.
    pub async fn close(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock());
        for task in &tasks {
            task.cancel();
        }
        for task in tasks {
            task.shutdown(SHUTDOWN_GRACE).await;
        }
    }
}

impl<T: Send + 'static> Drop for DeliveryBuffer<T> {
    fn drop(&mut self) {
        for task in self.tasks.get_mut().drain(..) {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use futures::stream;

    use super::*;

    fn message(body: &str) -> Message<String> {
        Message::new("events", body.to_string())
    }

    fn deliveries<const N: usize>(
        bodies: [&str; N],
    ) -> impl Stream<Item = Result<Message<String>, Infallible>> {
        stream::iter(bodies.map(|body| Ok(message(body))))
    }

    #[tokio::test(start_paused = true)]
    async fn delivers_then_reports_closed_once_streams_end() {
        let buffer = DeliveryBuffer::new("test", 4);
        buffer.forward("events", deliveries(["a"]));
        buffer.forward(
            "failing",
            stream::iter([Err::<Message<String>, _>("broken")]),
        );

        assert_eq!(
            buffer.recv(Duration::from_secs(1)).await.unwrap().payload,
            "a"
        );
        let error = buffer.recv(Duration::from_secs(1)).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::ExternalService);
    }

    #[tokio::test(start_paused = true)]
    async fn close_stops_backpressured_tasks_and_keeps_buffered_messages() {
        let buffer = DeliveryBuffer::new("test", 1);
        buffer.forward("events", deliveries(["a", "b"]));
        buffer.forward(
            "idle",
            stream::pending::<Result<Message<String>, Infallible>>(),
        );
        tokio::task::yield_now().await;

        buffer.close().await;

        assert_eq!(*buffer.live.borrow(), 0);
        assert_eq!(
            buffer.recv(Duration::from_secs(1)).await.unwrap().payload,
            "a"
        );
        let error = buffer.recv(Duration::from_secs(1)).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::ExternalService);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_or_unsubscribed_buffers_time_out() {
        let buffer = DeliveryBuffer::<String>::new("test", 1);
        let error = buffer.recv(Duration::from_secs(1)).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::Timeout);
        assert_eq!(
            buffer.recv(Duration::ZERO).await.unwrap_err().code(),
            ErrorCode::InvalidInput
        );

        buffer.forward(
            "idle",
            stream::pending::<Result<Message<String>, Infallible>>(),
        );
        let error = buffer.recv(Duration::from_secs(1)).await.unwrap_err();
        assert_eq!(error.code(), ErrorCode::Timeout);
    }
}
