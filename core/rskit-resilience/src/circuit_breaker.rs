use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rskit_errors::{AppError, AppResult, ErrorCode};
use tokio::time::Instant;

/// Observable circuit breaker state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CbState {
    /// Normal operation — requests pass through.
    Closed,
    /// Tripped — requests fail immediately without calling the upstream.
    Open,
    /// Recovering — a limited number of probe requests are allowed through.
    HalfOpen,
}

impl std::fmt::Display for CbState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            CbState::Closed => "closed",
            CbState::Open => "open",
            CbState::HalfOpen => "half-open",
        };
        f.write_str(name)
    }
}

/// Circuit breaker configuration.
#[derive(Clone)]
pub struct CbConfig {
    /// How many consecutive failures open the breaker.
    pub max_failures: usize,
    /// How long to stay open before moving to half-open.
    pub timeout: Duration,
    /// Max probe calls allowed in half-open state before closing.
    pub half_open_max_calls: usize,
    /// Decides whether an error counts against the upstream. When `None`, every error except a client error counts.
    ///
    /// Errors that do not count are recorded as successful calls, since the upstream answered. [`ErrorCode::Cancelled`] is never recorded either way.
    #[allow(clippy::type_complexity)]
    pub failure_if: Option<Arc<dyn Fn(&AppError) -> bool + Send + Sync>>,
    /// Optional closure invoked on every state transition `(from, to)`.
    pub on_state_change: Option<Arc<dyn Fn(CbState, CbState) + Send + Sync>>,
    /// Name for logging.
    pub name: String,
}

impl std::fmt::Debug for CbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CbConfig")
            .field("max_failures", &self.max_failures)
            .field("timeout", &self.timeout)
            .field("half_open_max_calls", &self.half_open_max_calls)
            .field("failure_if", &self.failure_if.as_ref().map(|_| "<fn>"))
            .field(
                "on_state_change",
                &self.on_state_change.as_ref().map(|_| "<fn>"),
            )
            .field("name", &self.name)
            .finish()
    }
}

impl Default for CbConfig {
    fn default() -> Self {
        Self {
            max_failures: 5,
            timeout: Duration::from_secs(30),
            half_open_max_calls: 3,
            failure_if: None,
            on_state_change: None,
            name: "cb".to_string(),
        }
    }
}

impl CbConfig {
    /// Create a new config with the given `name` and all other fields at defaults.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    /// Validate that breaker thresholds are bounded and non-zero.
    ///
    /// # Errors
    /// Returns an error when thresholds would make the breaker permanently unusable.
    pub fn validate(&self) -> AppResult<()> {
        if self.max_failures == 0 {
            return Err(AppError::invalid_input(
                "max_failures",
                "circuit breaker failure threshold must be greater than zero",
            ));
        }
        if self.half_open_max_calls == 0 {
            return Err(AppError::invalid_input(
                "half_open_max_calls",
                "half-open probe limit must be greater than zero",
            ));
        }
        Ok(())
    }

    /// Set the consecutive failure threshold that trips the breaker.
    #[must_use]
    pub fn with_max_failures(mut self, n: usize) -> Self {
        self.max_failures = n;
        self
    }

    /// Set how long the breaker stays open before entering half-open.
    #[must_use]
    pub fn with_timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    /// Set the maximum number of probe calls allowed in the half-open state.
    #[must_use]
    pub fn with_half_open_max_calls(mut self, n: usize) -> Self {
        self.half_open_max_calls = n;
        self
    }

    /// Override which errors count against the upstream.
    #[must_use]
    pub fn with_failure_if(
        mut self,
        f: impl Fn(&AppError) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.failure_if = Some(Arc::new(f));
        self
    }

    /// Register a closure invoked on every state transition `(from, to)`.
    #[must_use]
    pub fn with_on_state_change(
        mut self,
        f: impl Fn(CbState, CbState) + Send + Sync + 'static,
    ) -> Self {
        self.on_state_change = Some(Arc::new(f));
        self
    }
}

// ── Internal mutable state (held under parking_lot::Mutex) ─────────────────

struct Inner {
    state: CbState,
    /// Bumped on every transition and reset, so results from earlier admissions are ignored.
    generation: u64,
    failures: usize,
    successes: usize,
    probes_in_flight: usize,
    opened_at: Option<Instant>,
}

impl Inner {
    fn new() -> Self {
        Self {
            state: CbState::Closed,
            generation: 0,
            failures: 0,
            successes: 0,
            probes_in_flight: 0,
            opened_at: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Failure,
    Ignored,
}

/// An admitted call. Dropping it without recording an outcome (a cancelled future) frees its probe slot.
struct Permit<'a> {
    breaker: &'a CircuitBreaker,
    generation: u64,
    settled: bool,
}

impl Permit<'_> {
    fn record(mut self, outcome: Outcome) {
        self.settled = true;
        self.breaker.record(self.generation, outcome);
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.breaker.record(self.generation, Outcome::Ignored);
        }
    }
}

fn is_client_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::NotFound
            | ErrorCode::AlreadyExists
            | ErrorCode::Conflict
            | ErrorCode::InvalidInput
            | ErrorCode::MissingField
            | ErrorCode::InvalidFormat
            | ErrorCode::Unauthorized
            | ErrorCode::Forbidden
            | ErrorCode::TokenExpired
            | ErrorCode::InvalidToken
    )
}

/// Asynchronous circuit breaker.
///
/// `parking_lot::Mutex` is used for state; it is never held across `.await` points,
/// so async code remains efficient.
///
/// # State machine
///
/// ```text
/// Closed ──(>max_failures)──► Open ──(timeout elapsed)──► HalfOpen
///   ▲                                                          │
///   └──────────────(probes succeed)───────────────────────────┘
///                         │
///               (probe fails)──► Open
/// ```
#[derive(Clone)]
pub struct CircuitBreaker {
    inner: Arc<Mutex<Inner>>,
    config: Arc<CbConfig>,
}

impl CircuitBreaker {
    /// Create a new [`CircuitBreaker`] with the given configuration.
    ///
    /// # Errors
    /// Returns an error when the configuration is invalid.
    pub fn new(config: CbConfig) -> AppResult<Self> {
        config.validate()?;
        Ok(Self {
            inner: Arc::new(Mutex::new(Inner::new())),
            config: Arc::new(config),
        })
    }

    /// Return the current observable state of the breaker.
    pub fn state(&self) -> CbState {
        self.inner.lock().state
    }

    /// Return the current consecutive failure count.
    pub fn failures(&self) -> usize {
        self.inner.lock().failures
    }

    /// Reset the breaker to closed state with all counters zeroed. Calls still in flight are ignored.
    pub fn reset(&self) {
        let mut inner = self.inner.lock();
        let generation = inner.generation.wrapping_add(1);
        *inner = Inner::new();
        inner.generation = generation;
    }

    /// Execute `f` through the circuit breaker.
    ///
    /// - `Closed` / `HalfOpen` (within probe limit): calls `f`
    /// - `Open` (timeout not elapsed): returns `AppError::service_unavailable`
    ///
    /// Dropping the returned future before `f` completes records nothing and frees its probe slot.
    pub async fn execute<F, Fut, T>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = AppResult<T>>,
    {
        let permit = self.admit()?;
        let result = f().await;
        permit.record(self.classify(result.as_ref().err()));
        result
    }

    fn admit(&self) -> AppResult<Permit<'_>> {
        let (admitted, transition) = {
            let mut inner = self.inner.lock();
            let mut transition = None;
            if inner.state == CbState::Open
                && inner
                    .opened_at
                    .is_some_and(|opened| opened.elapsed() >= self.config.timeout)
            {
                transition = self.transition(&mut inner, CbState::HalfOpen);
            }
            let admitted = match inner.state {
                CbState::Closed => true,
                CbState::Open => false,
                CbState::HalfOpen => {
                    let room =
                        inner.probes_in_flight + inner.successes < self.config.half_open_max_calls;
                    if room {
                        inner.probes_in_flight += 1;
                    }
                    room
                }
            };
            (admitted.then_some(inner.generation), transition)
        };
        self.notify_transition(transition);

        match admitted {
            Some(generation) => Ok(Permit {
                breaker: self,
                generation,
                settled: false,
            }),
            None => Err(AppError::service_unavailable(&self.config.name)
                .with_detail("circuit_breaker_state", "open")),
        }
    }

    fn classify(&self, error: Option<&AppError>) -> Outcome {
        let Some(error) = error else {
            return Outcome::Success;
        };
        if error.code() == ErrorCode::Cancelled {
            return Outcome::Ignored;
        }
        let failed = self.config.failure_if.as_ref().map_or_else(
            || !is_client_error(error.code()),
            |predicate| predicate(error),
        );
        if failed {
            Outcome::Failure
        } else {
            Outcome::Success
        }
    }

    fn record(&self, generation: u64, outcome: Outcome) {
        let transition = {
            let mut inner = self.inner.lock();
            if inner.generation != generation {
                return;
            }
            let half_open = inner.state == CbState::HalfOpen;
            if half_open {
                inner.probes_in_flight = inner.probes_in_flight.saturating_sub(1);
            }
            match outcome {
                Outcome::Success if half_open => {
                    inner.successes += 1;
                    if inner.successes >= self.config.half_open_max_calls {
                        self.transition(&mut inner, CbState::Closed)
                    } else {
                        None
                    }
                }
                Outcome::Success => {
                    inner.failures = 0;
                    None
                }
                Outcome::Failure => {
                    inner.failures += 1;
                    if half_open || inner.failures >= self.config.max_failures {
                        self.transition(&mut inner, CbState::Open)
                    } else {
                        None
                    }
                }
                Outcome::Ignored => None,
            }
        };
        self.notify_transition(transition);
    }

    fn transition(&self, inner: &mut Inner, to: CbState) -> Option<(CbState, CbState)> {
        let from = inner.state;
        if from == to {
            return None;
        }
        inner.state = to;
        inner.generation = inner.generation.wrapping_add(1);
        inner.probes_in_flight = 0;
        inner.successes = 0;
        match to {
            CbState::Open => inner.opened_at = Some(Instant::now()),
            CbState::Closed => inner.failures = 0,
            CbState::HalfOpen => {}
        }
        tracing::debug!(
            cb = %self.config.name,
            from = ?from,
            to = ?to,
            "circuit breaker state transition"
        );
        Some((from, to))
    }

    fn notify_transition(&self, transition: Option<(CbState, CbState)>) {
        let Some((from, to)) = transition else {
            return;
        };
        if let Some(cb) = &self.config.on_state_change {
            cb(from, to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rskit_errors::{AppError, ErrorCode};

    fn make_cb(max_failures: usize) -> CircuitBreaker {
        CircuitBreaker::new(CbConfig::new("test-cb").with_max_failures(max_failures)).unwrap()
    }

    #[tokio::test]
    async fn execute_passes_through_success() {
        let cb = make_cb(3);
        let result = cb.execute(|| async { Ok::<i32, AppError>(7) }).await;
        assert_eq!(result.unwrap(), 7);
        assert_eq!(cb.state(), CbState::Closed);
    }

    #[tokio::test]
    async fn state_is_closed_initially() {
        let cb = make_cb(3);
        assert_eq!(cb.state(), CbState::Closed);
    }

    #[tokio::test]
    async fn execute_opens_after_max_failures_consecutive_failures() {
        let cb = make_cb(3);

        for _ in 0..3 {
            let _ = cb
                .execute(|| async {
                    Err::<i32, AppError>(AppError::new(ErrorCode::ConnectionFailed, "fail"))
                })
                .await;
        }

        assert_eq!(cb.state(), CbState::Open);
    }

    #[tokio::test]
    async fn execute_rejects_immediately_when_open() {
        let cb = make_cb(2);

        // Trip the breaker
        for _ in 0..2 {
            let _ = cb
                .execute(|| async {
                    Err::<i32, AppError>(AppError::new(ErrorCode::Internal, "fail"))
                })
                .await;
        }
        assert_eq!(cb.state(), CbState::Open);

        // Next call should be rejected without calling the function
        let result = cb.execute(|| async { Ok::<i32, AppError>(42) }).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn failures_resets_to_zero_on_success_in_closed_state() {
        let cb = make_cb(5);

        // Cause some failures but not enough to open
        for _ in 0..2 {
            let _ = cb
                .execute(|| async {
                    Err::<i32, AppError>(AppError::new(ErrorCode::Internal, "fail"))
                })
                .await;
        }
        assert_eq!(cb.failures(), 2);

        // A success should reset failures
        let _ = cb.execute(|| async { Ok::<i32, AppError>(1) }).await;
        assert_eq!(cb.failures(), 0);
        assert_eq!(cb.state(), CbState::Closed);
    }

    #[tokio::test]
    async fn reset_restores_closed_state() {
        let cb = make_cb(2);

        for _ in 0..2 {
            let _ = cb
                .execute(|| async {
                    Err::<i32, AppError>(AppError::new(ErrorCode::Internal, "fail"))
                })
                .await;
        }
        assert_eq!(cb.state(), CbState::Open);

        cb.reset();
        assert_eq!(cb.state(), CbState::Closed);
        assert_eq!(cb.failures(), 0);
    }

    #[test]
    fn new_rejects_invalid_thresholds() {
        assert!(CircuitBreaker::new(CbConfig::new("zero-failures").with_max_failures(0)).is_err());
        assert!(
            CircuitBreaker::new(CbConfig::new("zero-probes").with_half_open_max_calls(0)).is_err()
        );
    }

    #[test]
    fn config_debug_reports_callback_without_exposing_closure() {
        let config = CbConfig::new("debug-cb").with_on_state_change(|_, _| {});

        let formatted = format!("{config:?}");

        assert!(formatted.contains("debug-cb"));
        assert!(formatted.contains("<fn>"));
    }

    #[test]
    fn state_display_renders_canonical_names() {
        assert_eq!(CbState::Closed.to_string(), "closed");
        assert_eq!(CbState::Open.to_string(), "open");
        assert_eq!(CbState::HalfOpen.to_string(), "half-open");
    }

    #[tokio::test(start_paused = true)]
    async fn open_breaker_moves_to_half_open_with_virtual_time() {
        let cb = CircuitBreaker::new(
            CbConfig::new("virtual")
                .with_max_failures(1)
                .with_timeout(Duration::from_secs(5))
                .with_half_open_max_calls(1),
        )
        .unwrap();

        let _ = cb
            .execute(|| async { Err::<(), AppError>(AppError::new(ErrorCode::Internal, "fail")) })
            .await;
        assert_eq!(cb.state(), CbState::Open);

        tokio::time::advance(Duration::from_secs(5)).await;
        let result = cb.execute(|| async { Ok::<_, AppError>(()) }).await;

        assert!(result.is_ok());
        assert_eq!(cb.state(), CbState::Closed);
    }

    #[tokio::test(start_paused = true)]
    async fn half_open_probe_failure_reopens_breaker() {
        let cb = CircuitBreaker::new(
            CbConfig::new("reopen")
                .with_max_failures(1)
                .with_timeout(Duration::from_secs(1))
                .with_half_open_max_calls(1),
        )
        .unwrap();

        let _ = cb
            .execute(|| async { Err::<(), AppError>(AppError::new(ErrorCode::Internal, "boom")) })
            .await;
        assert_eq!(cb.state(), CbState::Open);

        tokio::time::advance(Duration::from_secs(2)).await;
        let probe = cb
            .execute(|| async {
                Err::<(), AppError>(AppError::new(ErrorCode::Internal, "still bad"))
            })
            .await;

        assert!(probe.is_err());
        assert_eq!(cb.state(), CbState::Open);
    }

    #[tokio::test]
    async fn open_to_half_open_transition_consumes_probe_slot() {
        let cb = CircuitBreaker::new(
            CbConfig::new("probe-limit")
                .with_max_failures(1)
                .with_timeout(Duration::ZERO)
                .with_half_open_max_calls(1),
        )
        .unwrap();

        let _ = cb
            .execute(|| async { Err::<(), AppError>(AppError::new(ErrorCode::Internal, "fail")) })
            .await;
        assert_eq!(cb.state(), CbState::Open);

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let first_probe = {
            let cb = cb.clone();
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                cb.execute(|| async move {
                    started_tx.send(()).unwrap();
                    release.notified().await;
                    Ok::<_, AppError>(())
                })
                .await
            })
        };
        started_rx.await.unwrap();

        let second_probe = cb.execute(|| async { Ok::<_, AppError>(()) }).await;
        assert!(second_probe.is_err());

        release.notify_one();
        assert!(first_probe.await.unwrap().is_ok());
        assert_eq!(cb.state(), CbState::Closed);
    }

    fn single_probe(name: &str) -> CircuitBreaker {
        CircuitBreaker::new(
            CbConfig::new(name)
                .with_max_failures(1)
                .with_timeout(Duration::from_secs(1))
                .with_half_open_max_calls(1),
        )
        .unwrap()
    }

    async fn fail(cb: &CircuitBreaker, code: ErrorCode) {
        let _ = cb
            .execute(|| async { Err::<(), AppError>(AppError::new(code, "fail")) })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropped_probe_releases_its_slot() {
        let cb = single_probe("dropped");
        fail(&cb, ErrorCode::Internal).await;
        tokio::time::advance(Duration::from_secs(1)).await;

        let probe = tokio::time::timeout(
            Duration::from_secs(1),
            cb.execute(std::future::pending::<AppResult<()>>),
        )
        .await;
        assert!(probe.is_err(), "the probe must be cancelled");

        let next = cb.execute(|| async { Ok::<_, AppError>(()) }).await;
        assert!(next.is_ok(), "a cancelled probe must not wedge the breaker");
        assert_eq!(cb.state(), CbState::Closed);
    }

    #[tokio::test]
    async fn client_errors_and_cancellation_do_not_trip_the_breaker() {
        let cb = make_cb(1);
        for code in [
            ErrorCode::NotFound,
            ErrorCode::InvalidInput,
            ErrorCode::Unauthorized,
            ErrorCode::Conflict,
            ErrorCode::Cancelled,
        ] {
            fail(&cb, code).await;
        }
        assert_eq!(cb.state(), CbState::Closed);
        assert_eq!(cb.failures(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn results_admitted_before_a_transition_are_ignored() {
        let cb = single_probe("stale");
        let release = Arc::new(tokio::sync::Notify::new());
        let slow = tokio::spawn({
            let (cb, release) = (cb.clone(), Arc::clone(&release));
            async move {
                cb.execute(|| async move {
                    release.notified().await;
                    Ok::<_, AppError>(())
                })
                .await
            }
        });
        tokio::task::yield_now().await;

        fail(&cb, ErrorCode::Internal).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        let probe = tokio::spawn({
            let cb = cb.clone();
            async move { cb.execute(std::future::pending::<AppResult<()>>).await }
        });
        tokio::task::yield_now().await;
        assert_eq!(cb.state(), CbState::HalfOpen);

        release.notify_one();
        slow.await.unwrap().unwrap();
        assert_eq!(
            cb.state(),
            CbState::HalfOpen,
            "a stale success must not close the breaker"
        );
        probe.abort();
    }

    #[tokio::test]
    async fn state_change_callback_observes_open_half_open_and_closed_transitions() {
        let transitions = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&transitions);
        let cb = CircuitBreaker::new(
            CbConfig::new("callbacks")
                .with_max_failures(1)
                .with_timeout(Duration::ZERO)
                .with_half_open_max_calls(1)
                .with_on_state_change(move |from, to| observed.lock().push((from, to))),
        )
        .unwrap();

        let _ = cb
            .execute(|| async { Err::<(), AppError>(AppError::new(ErrorCode::Internal, "fail")) })
            .await;
        let _ = cb.execute(|| async { Ok::<_, AppError>(()) }).await;

        assert_eq!(
            *transitions.lock(),
            vec![
                (CbState::Closed, CbState::Open),
                (CbState::Open, CbState::HalfOpen),
                (CbState::HalfOpen, CbState::Closed),
            ]
        );
    }
}
