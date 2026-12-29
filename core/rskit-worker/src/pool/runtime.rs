//! The worker pool runtime: submission, the runner loop, and task execution.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, broadcast, mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use rskit_errors::{AppError, AppResult, ErrorCode};

use crate::event::Event;
use crate::handler::Handler;
use crate::task::TaskHandle;

use super::config::{OverflowPolicy, PoolConfig, PoolStats};
use super::queue::{PushRejectError, QueueReceiver, SubmitQueue};

struct Envelope<I, O: Clone + Send + 'static> {
    id: Uuid,
    input: I,
    events_bcast: broadcast::Sender<Event<O>>,
    result_tx: oneshot::Sender<AppResult<O>>,
    cancel: CancellationToken,
    event_buffer: usize,
}
/// A bounded async worker pool.
pub struct Pool<I, O>
where
    I: Send + 'static,
    O: Send + Clone + 'static,
{
    name: String,
    queue: SubmitQueue<Envelope<I, O>>,
    semaphore: Arc<Semaphore>,
    capacity: usize,
    event_buffer: usize,
    overflow_policy: OverflowPolicy,
    grace_period: Duration,
    shutdown: CancellationToken,
    /// Parent of every task's cancellation token.
    tasks: CancellationToken,
    runner: Option<JoinHandle<()>>,
}

impl<I, O> Pool<I, O>
where
    I: Send + 'static,
    O: Send + Clone + 'static,
{
    /// Create a new pool backed by `handler`.
    ///
    /// `config.size` is clamped to a minimum of 1 (a zero-sized pool can never execute tasks because no permits would be available);
    /// a `tracing` warn is emitted when this clamp engages.
    pub fn new(handler: Arc<dyn Handler<I, O>>, config: PoolConfig) -> Self {
        let size = if config.size == 0 {
            tracing::warn!(
                pool = %config.name,
                "PoolConfig::size was 0, clamping to 1; a zero-sized pool can never execute tasks"
            );
            1
        } else {
            config.size
        };
        let semaphore = Arc::new(Semaphore::new(size));
        let (queue, receiver) = SubmitQueue::<Envelope<I, O>>::new(config.queue_size);
        let shutdown = CancellationToken::new();

        let runner = tokio::spawn(runner_loop(
            config.name.clone(),
            handler,
            receiver,
            semaphore.clone(),
            shutdown.clone(),
        ));

        Pool {
            name: config.name,
            queue,
            semaphore,
            capacity: size,
            event_buffer: config.event_buffer,
            overflow_policy: config.overflow_policy,
            grace_period: config.grace_period,
            shutdown,
            tasks: CancellationToken::new(),
            runner: Some(runner),
        }
    }

    /// Submit a task; returns a [`TaskHandle`] immediately.
    pub async fn submit(&self, input: I) -> AppResult<TaskHandle<O>> {
        let id = Uuid::new_v4();
        let (bcast_tx, bcast_rx) = broadcast::channel::<Event<O>>(self.event_buffer.max(1));
        let (result_tx, result_rx) = oneshot::channel::<AppResult<O>>();
        let cancel = self.tasks.child_token();

        let handle = TaskHandle::new(id, bcast_rx, result_rx, cancel.clone());
        let envelope = Envelope {
            id,
            input,
            events_bcast: bcast_tx,
            result_tx,
            cancel,
            event_buffer: self.event_buffer.max(1),
        };

        match self.overflow_policy {
            OverflowPolicy::Block => {
                self.queue.push_block(envelope).await.map_err(|_| {
                    AppError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("pool '{}' is shut down", self.name),
                    )
                })?;
            }
            OverflowPolicy::Reject => {
                self.queue.push_reject(envelope).map_err(|err| match err {
                    PushRejectError::Closed(_) => AppError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("pool '{}' is shut down", self.name),
                    ),
                    PushRejectError::Full(_) => AppError::rate_limited()
                        .with_detail("pool", self.name.clone())
                        .with_detail("overflow_policy", "reject"),
                })?;
            }
            OverflowPolicy::DropOldest => {
                let dropped = self.queue.push_drop_oldest(envelope).map_err(|_| {
                    AppError::new(
                        ErrorCode::ServiceUnavailable,
                        format!("pool '{}' is shut down", self.name),
                    )
                })?;
                if let Some(dropped) = dropped {
                    notify_dropped_task(dropped, &self.name);
                }
            }
        }

        Ok(handle)
    }

    /// Snapshot of pool activity.
    pub fn stats(&self) -> PoolStats {
        let running = self
            .capacity
            .saturating_sub(self.semaphore.available_permits());
        PoolStats {
            name: self.name.clone(),
            running,
            capacity: self.capacity,
        }
    }

    /// Number of permits currently available for task execution.
    #[must_use]
    pub fn available_permits(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// Stop accepting work and cancel accepted tasks that have not started.
    ///
    /// New submissions return [`ErrorCode::ServiceUnavailable`]; unstarted task handles return [`ErrorCode::Cancelled`]. Running tasks retain their existing cancellation tokens.
    pub fn close(&self) {
        self.shutdown.cancel();
        self.queue.close();
    }

    /// Stop accepting work, cancel every task's token, and wait up to the grace period for running tasks.
    pub async fn shutdown(mut self) -> AppResult<()> {
        self.close();
        self.tasks.cancel();
        if let Some(runner) = self.runner.take() {
            let mut runner = runner;
            let wait = tokio::time::timeout(self.grace_period, &mut runner).await;
            match wait {
                Ok(joined) => joined.map_err(|err| {
                    AppError::new(
                        ErrorCode::Internal,
                        format!("pool '{}' runner failed during shutdown: {err}", self.name),
                    )
                })?,
                Err(_) => {
                    tracing::warn!(
                        pool = %self.name,
                        grace_period_ms = self.grace_period.as_millis(),
                        "shutdown grace period elapsed; aborting runner"
                    );
                    self.shutdown.cancel();
                    runner.abort();
                    let _ = runner.await;
                }
            }
        }
        Ok(())
    }
}

impl<I, O> Drop for Pool<I, O>
where
    I: Send + 'static,
    O: Send + Clone + 'static,
{
    fn drop(&mut self) {
        self.close();
        self.tasks.cancel();
        if let Some(runner) = self.runner.take() {
            runner.abort();
        }
    }
}

fn notify_dropped_task<I, O>(envelope: Envelope<I, O>, pool_name: &str)
where
    O: Clone + Send + 'static,
{
    let error = AppError::rate_limited()
        .with_detail("pool", pool_name.to_string())
        .with_detail("overflow_policy", "drop_oldest");
    let _ = envelope.events_bcast.send(Event::error(
        envelope.id,
        format!("{pool_name}/queue"),
        error.message().to_string(),
    ));
    let _ = envelope.result_tx.send(Err(error));
}

/// Cancel accepted work that shutdown prevented from starting, without masking errors from running tasks.
fn fail_envelope_shutdown<I, O>(envelope: Envelope<I, O>, pool_name: &str)
where
    O: Clone + Send + 'static,
{
    let error = AppError::cancelled(format!("queued task in pool '{pool_name}'"));
    let _ = envelope.events_bcast.send(Event::error(
        envelope.id,
        format!("{pool_name}/shutdown"),
        error.message().to_string(),
    ));
    let _ = envelope.result_tx.send(Err(error));
}

async fn runner_loop<I, O>(
    pool_name: String,
    handler: Arc<dyn Handler<I, O>>,
    receiver: QueueReceiver<Envelope<I, O>>,
    semaphore: Arc<Semaphore>,
    shutdown: CancellationToken,
) where
    I: Send + 'static,
    O: Send + Clone + 'static,
{
    let mut join_set: JoinSet<()> = JoinSet::new();

    loop {
        let envelope = tokio::select! {
            biased;

            _ = shutdown.cancelled() => {
                tracing::info!(pool = %pool_name, "shutdown requested, draining");
                break;
            }

            Some(res) = join_set.join_next() => {
                if let Err(e) = res
                    && e.is_panic() {
                        tracing::error!(pool = %pool_name, "task panicked: {:?}", e);
                    }
                continue;
            }

            envelope = receiver.recv() => {
                match envelope {
                    Some(e) => e,
                    None => break,
                }
            }
        };

        let permit = tokio::select! {
            biased;

            _ = shutdown.cancelled() => {
                tracing::info!(pool = %pool_name, "shutdown requested while waiting for permit; failing dequeued task");
                fail_envelope_shutdown(envelope, &pool_name);
                break;
            }

            permit = semaphore.clone().acquire_owned() => {
                match permit {
                    Ok(p) => p,
                    Err(_) => {
                        fail_envelope_shutdown(envelope, &pool_name);
                        break;
                    }
                }
            }
        };

        let handler = handler.clone();
        let pool = pool_name.clone();
        join_set.spawn(async move {
            let _permit = permit;
            run_task(pool, handler, envelope).await;
        });

        // Reap completed tasks without blocking.
        while let Some(res) = join_set.try_join_next() {
            if let Err(e) = res
                && e.is_panic()
            {
                tracing::error!(pool = %pool_name, "task panicked: {:?}", e);
            }
        }
    }

    // The queue is closed, so cancel its remaining accepted work before draining running tasks.
    while let Some(envelope) = receiver.recv().await {
        fail_envelope_shutdown(envelope, &pool_name);
    }

    while let Some(res) = join_set.join_next().await {
        if let Err(e) = res
            && e.is_panic()
        {
            tracing::error!(pool = %pool_name, "panic during drain: {:?}", e);
        }
    }

    tracing::info!(pool = %pool_name, "pool runner exited");
}

async fn run_task<I, O>(pool_name: String, handler: Arc<dyn Handler<I, O>>, env: Envelope<I, O>)
where
    I: Send + 'static,
    O: Send + Clone + 'static,
{
    let Envelope {
        id: task_id,
        input,
        events_bcast,
        result_tx,
        cancel,
        event_buffer,
    } = env;
    let worker_id = format!("{pool_name}/{task_id}");

    let result = if cancel.is_cancelled() {
        Err(AppError::cancelled(format!("task in pool '{pool_name}'")))
    } else {
        // Events are forwarded from this task so they are all published before the outcome.
        let (emit_tx, mut emit_rx) = mpsc::channel::<Event<O>>(event_buffer);
        tracing::debug!(pool = %pool_name, task_id = %task_id, "task started");
        let handling = handler.handle(input, emit_tx, cancel);
        tokio::pin!(handling);
        let result = loop {
            tokio::select! {
                biased;
                Some(event) = emit_rx.recv() => {
                    let _ = events_bcast.send(event);
                }
                result = &mut handling => break result,
            }
        };
        emit_rx.close();
        while let Some(event) = emit_rx.recv().await {
            let _ = events_bcast.send(event);
        }
        result
    };

    match &result {
        Ok(_) => tracing::debug!(pool = %pool_name, task_id = %task_id, "task succeeded"),
        Err(e) => tracing::warn!(pool = %pool_name, task_id = %task_id, error = %e, "task failed"),
    }

    let final_event = match &result {
        Ok(v) => Event::result(task_id, &worker_id, v.clone()),
        Err(e) => Event::error(task_id, &worker_id, e.to_string()),
    };
    let _ = events_bcast.send(final_event);
    let _ = result_tx.send(result);
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    struct EchoHandler;

    #[async_trait::async_trait]
    impl Handler<u32, u32> for EchoHandler {
        async fn handle(
            &self,
            task: u32,
            _emit: mpsc::Sender<Event<u32>>,
            _cancel: CancellationToken,
        ) -> AppResult<u32> {
            Ok(task)
        }
    }
    #[tokio::test]
    async fn closed_pool_submit_reports_service_unavailable_for_each_policy() {
        for overflow_policy in [
            OverflowPolicy::Block,
            OverflowPolicy::Reject,
            OverflowPolicy::DropOldest,
        ] {
            let pool = Pool::new(
                Arc::new(EchoHandler),
                PoolConfig::new("closed")
                    .with_queue_size(1)
                    .with_overflow_policy(overflow_policy),
            );
            pool.close();

            let error = match pool.submit(1).await {
                Ok(handle) => handle.result().await.unwrap_err(),
                Err(error) => error,
            };

            assert_eq!(error.code(), ErrorCode::ServiceUnavailable);
        }
    }

    #[tokio::test]
    async fn pool_stats_and_successful_result_are_reported() {
        let pool = Pool::new(
            Arc::new(EchoHandler),
            PoolConfig::new("echo")
                .with_size(0)
                .with_grace_period(Duration::from_millis(50)),
        );

        let stats = pool.stats();
        assert_eq!(stats.name, "echo");
        assert_eq!(stats.capacity, 1);
        assert!(pool.available_permits() <= 1);

        let handle = pool.submit(7).await.unwrap();
        let mut events = handle.events();
        assert_eq!(handle.result().await.unwrap(), 7);
        let event = events.try_recv().unwrap();
        assert_eq!(event.data, Some(7));

        pool.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn queued_tasks_are_cancelled_on_shutdown() {
        use std::sync::Arc;

        use tokio::sync::Notify;

        struct GateHandler {
            started: Arc<Notify>,
            release: Arc<Notify>,
        }

        #[async_trait::async_trait]
        impl Handler<u32, u32> for GateHandler {
            async fn handle(
                &self,
                task: u32,
                _emit: mpsc::Sender<Event<u32>>,
                _cancel: CancellationToken,
            ) -> AppResult<u32> {
                self.started.notify_one();
                self.release.notified().await;
                Ok(task)
            }
        }

        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let pool = Pool::new(
            Arc::new(GateHandler {
                started: started.clone(),
                release: release.clone(),
            }),
            PoolConfig::new("drain")
                .with_size(1)
                .with_queue_size(8)
                .with_grace_period(Duration::from_millis(50)),
        );

        // The first task occupies the single worker permit and blocks, so the
        // rest stay queued (or dequeued awaiting the permit).
        let _running = pool.submit(1).await.unwrap();
        started.notified().await;
        let queued = vec![
            pool.submit(2).await.unwrap(),
            pool.submit(3).await.unwrap(),
            pool.submit(4).await.unwrap(),
        ];

        // Accepted but unstarted work is cancelled; new submissions remain unavailable.
        pool.close();

        for handle in queued {
            let error = handle.result().await.expect_err("queued task must fail");
            assert_eq!(
                error.code(),
                ErrorCode::Cancelled,
                "shutdown must cancel accepted work rather than report an infrastructure failure"
            );
        }

        // Let the blocked task finish so the runner can exit cleanly.
        release.notify_one();
        pool.shutdown().await.unwrap();
    }
}
