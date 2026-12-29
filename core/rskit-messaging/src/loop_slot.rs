//! The one record of a consumer's background loop, so starting and stopping cannot race.

use std::time::Duration;

use parking_lot::Mutex;
use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_stream::SpawnedTask;

enum Slot {
    Idle,
    Running(SpawnedTask),
    Stopping,
}

pub(crate) struct LoopSlot(Mutex<Slot>);

/// Holds the slot until teardown after [`LoopSlot::stop`] completes.
pub(crate) struct Stopping<'a>(&'a LoopSlot);

impl Drop for Stopping<'_> {
    fn drop(&mut self) {
        *self.0.0.lock() = Slot::Idle;
    }
}

impl LoopSlot {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Slot::Idle))
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(&*self.0.lock(), Slot::Running(task) if !task.is_finished())
    }

    /// Spawn the loop unless one is running or stopping. A loop that ended on its own can be replaced.
    pub(crate) fn start(&self, what: &str, spawn: impl FnOnce() -> SpawnedTask) -> AppResult<()> {
        let mut slot = self.0.lock();
        match &*slot {
            Slot::Running(task) if !task.is_finished() => {
                Err(state_error(what, "is already running"))
            }
            Slot::Stopping => Err(state_error(what, "is stopping")),
            Slot::Idle | Slot::Running(_) => {
                *slot = Slot::Running(spawn());
                drop(slot);
                Ok(())
            }
        }
    }

    /// Cancel the loop and wait up to `grace` for it.
    pub(crate) async fn stop(&self, what: &str, grace: Duration) -> AppResult<Stopping<'_>> {
        let task = self.take_running(what)?;
        let stopping = Stopping(self);
        task.shutdown(grace).await;
        Ok(stopping)
    }

    fn take_running(&self, what: &str) -> AppResult<SpawnedTask> {
        let mut slot = self.0.lock();
        match std::mem::replace(&mut *slot, Slot::Stopping) {
            Slot::Running(task) => Ok(task),
            other => {
                *slot = other;
                drop(slot);
                Err(state_error(what, "is not running"))
            }
        }
    }
}

fn state_error(what: &str, state: &str) -> AppError {
    AppError::new(ErrorCode::InvalidInput, format!("{what} {state}"))
}
