use std::time::Duration;

use parking_lot::Mutex;
use rskit_process::{
    ErrorCode, InheritedIo, InputPolicy, ObservedIo, OutputObserver, OutputPolicy, ProcessConfig,
    ProcessIo, ProcessSpec, run, run_with_cancel,
};
use rskit_testutil::TestWorkspace;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn runs_command_and_captures_stdout() {
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "hello"]);
    let result = run_with_cancel(
        &command,
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(result.stdout, "hello");
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, Some(0));
    assert!(result.success());
}

#[tokio::test]
async fn async_run_with_no_timeout_waits_for_successful_exit() {
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "no-timeout"]);
    let config = ProcessConfig::default().with_timeout(None);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.stdout, "no-timeout");
    assert_eq!(result.exit_code, Some(0));
    assert!(!result.timed_out);
    assert!(!result.cancelled);
}

#[tokio::test]
async fn async_run_with_no_timeout_observes_cancellation() {
    let command = ProcessSpec::new("/bin/sh").args(["-c", "while :; do sleep 1; done"]);
    let cancel = CancellationToken::new();
    let child_cancel = cancel.clone();
    let handle = tokio::spawn(async move {
        run_with_cancel(
            &command,
            &ProcessConfig::default()
                .with_timeout(None)
                .with_lifecycle_policy(
                    rskit_process::LifecyclePolicy::default()
                        .with_grace_period(Duration::from_millis(10)),
                ),
            child_cancel,
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel.cancel();
    let result = handle.await.unwrap().unwrap();

    assert!(result.cancelled);
    assert!(!result.timed_out);
}

#[tokio::test]
async fn async_run_rejects_empty_program_and_reports_spawn_failure() {
    let empty = run_with_cancel(
        &ProcessSpec::new(""),
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(empty.code(), ErrorCode::InvalidInput);

    let missing = run_with_cancel(
        &ProcessSpec::new("/definitely/not/rskit-process-missing"),
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(missing.code(), ErrorCode::NotFound);
    assert!(missing.to_string().contains("failed to spawn process"));
}

#[tokio::test]
async fn writes_stdin_to_process() {
    let command = ProcessSpec::new("/bin/cat");
    let config = ProcessConfig::default().with_input(InputPolicy::Bytes(b"echoed".to_vec()));
    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.stdout, "echoed");
}

#[tokio::test]
async fn async_run_observes_timeout_while_writing_stdin() {
    let stdin = vec![b'x'; 2 * 1024 * 1024];
    let command = ProcessSpec::new("/bin/sh").args([
        "-c",
        "dd if=/dev/zero bs=1024 count=256 2>/dev/null; cat >/dev/null; printf done >&2",
    ]);
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_secs(2)))
        .with_input(InputPolicy::Bytes(stdin))
        .with_max_output_bytes(1024);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert!(result.stdout_truncated);
    assert_eq!(result.stderr, "done");
}

#[tokio::test]
async fn async_run_treats_stdin_broken_pipe_as_success() {
    let command = ProcessSpec::new("/usr/bin/true");
    let config =
        ProcessConfig::default().with_input(InputPolicy::Bytes(vec![b'x'; 2 * 1024 * 1024]));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
}

#[tokio::test]
async fn async_run_applies_working_directory_empty_env_and_overrides() {
    let workspace = TestWorkspace::new("async-dir-env");
    let dir = workspace.path();
    let result = run_with_cancel(
        &ProcessSpec::new("/bin/sh")
            .arg("-c")
            .arg("printf '%s:%s:%s' \"$PWD\" \"$ONLY_ME\" \"${RSKIT_MISSING-unset}\"")
            .dir(dir)
            .env("ONLY_ME", "present")
            .empty_env(),
        &ProcessConfig::default().with_timeout(None),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(result.success());
    assert!(result.stdout.contains(dir.to_string_lossy().as_ref()));
    assert!(result.stdout.contains(":present:unset"));
}

#[tokio::test]
async fn scrub_env_starts_with_empty_environment() {
    let command = ProcessSpec::new("/usr/bin/env")
        .env("ONLY_ME", "present")
        .empty_env();
    let result = run_with_cancel(
        &command,
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(result.stdout.contains("ONLY_ME=present"));
    assert!(!result.stdout.contains("PATH="));
}

#[tokio::test]
async fn env_remove_drops_inherited_variables_before_overrides() {
    let command = ProcessSpec::new("/usr/bin/env")
        .env_remove("PATH")
        .env_remove("HOME")
        .env("HOME", "override");
    let result = run_with_cancel(
        &command,
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(result.stdout.lines().any(|line| line == "HOME=override"));
    assert!(!result.stdout.lines().any(|line| line.starts_with("PATH=")));
}

#[tokio::test]
async fn max_output_bytes_limits_captured_output() {
    let payload = "x".repeat(256);
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", payload.as_str()]);
    let config = ProcessConfig::default().with_max_output_bytes(32);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.stdout.len(), 32);
    assert!(result.stdout.chars().all(|ch| ch == 'x'));
}

#[tokio::test]
async fn observer_handles_non_utf8_output_lossily() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let command = ProcessSpec::new("/usr/bin/printf").args(["%b", "\\377\\n"]);
    let config = ProcessConfig::default().with_io(ProcessIo::observed(ObservedIo::new(
        OutputObserver::new().with_stdout_line({
            let observed = Arc::clone(&observed);
            move |line| observed.lock().push(line.to_string())
        }),
    )));
    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert_eq!(observed.lock().as_slice(), ["�"]);
}

#[tokio::test]
async fn observer_caps_long_lines_before_newline() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "x".repeat(128).as_str()]);
    let config = ProcessConfig::default().with_io(ProcessIo::observed(
        ObservedIo::new(OutputObserver::new().with_stdout_line({
            let observed = Arc::clone(&observed);
            move |line| observed.lock().push(line.to_string())
        }))
        .with_output(OutputPolicy::captured().with_max_output_bytes(32)),
    ));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert_eq!(result.stdout.len(), 32);
    assert_eq!(observed.lock().as_slice(), ["x".repeat(32)]);
}

#[tokio::test]
async fn observer_runs_when_capture_output_is_disabled() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let command = ProcessSpec::new("/usr/bin/printf").args(["observed\\n"]);
    let config = ProcessConfig::default().with_io(ProcessIo::observed(
        ObservedIo::new(OutputObserver::new().with_stdout_line({
            let observed = Arc::clone(&observed);
            move |line| observed.lock().push(line.to_string())
        }))
        .with_output(OutputPolicy::observe_only()),
    ));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert!(result.stdout.is_empty());
    assert!(result.stdout_bytes.is_empty());
    assert_eq!(observed.lock().as_slice(), ["observed"]);
}

#[tokio::test]
async fn a_slow_bytes_sink_receives_all_output_without_loss() {
    const TOTAL: usize = 2 * 1024 * 1024;
    let (sink_tx, mut sink_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    let consumer = tokio::spawn(async move {
        let mut received = 0;
        while let Some(chunk) = sink_rx.recv().await {
            received += chunk.len();
            tokio::task::yield_now().await;
        }
        received
    });
    let command = ProcessSpec::new("/bin/sh").args(["-c", "head -c 2097152 /dev/zero"]);
    let config = ProcessConfig::default().with_io(ProcessIo::observed(
        ObservedIo::new(
            OutputObserver::new().with_stdout_bytes(move |bytes: Vec<u8>| {
                let sink_tx = sink_tx.clone();
                async move {
                    sink_tx.send(bytes).await.unwrap();
                    Ok(())
                }
            }),
        )
        .with_output(OutputPolicy::observe_only()),
    ));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();
    drop(config);

    assert!(result.success());
    assert_eq!(consumer.await.unwrap(), TOTAL);
}

#[tokio::test]
async fn incomplete_observed_delivery_returns_a_timeout_after_child_exit() {
    let observer = OutputObserver::new().with_stdout_bytes(|_| async {
        std::future::pending::<rskit_process::AppResult<()>>().await
    });
    let config = ProcessConfig::default()
        .with_lifecycle_policy(
            rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(50)),
        )
        .with_io(ProcessIo::observed(
            ObservedIo::new(observer).with_output(OutputPolicy::observe_only()),
        ));
    let error = run_with_cancel(
        &ProcessSpec::new("/usr/bin/printf").arg("final diagnostic"),
        &config,
        CancellationToken::new(),
    )
    .await
    .expect_err("incomplete observed output");
    assert_eq!(error.code(), rskit_process::ErrorCode::Timeout);
    assert!(error.to_string().contains("output delivery"));
}

#[tokio::test]
async fn observer_forwards_raw_bytes_when_capture_output_is_disabled() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let command = ProcessSpec::new("/usr/bin/printf").args(["%b", "\\377raw"]);
    let config = ProcessConfig::default().with_io(ProcessIo::observed(
        ObservedIo::new(OutputObserver::new().with_stdout_bytes({
            let observed = Arc::clone(&observed);
            move |bytes: Vec<u8>| {
                observed.lock().extend_from_slice(&bytes);
                async { Ok(()) }
            }
        }))
        .with_output(OutputPolicy::observe_only()),
    ));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert!(result.stdout_bytes.is_empty());
    assert_eq!(observed.lock().as_slice(), b"\xffraw");
}

#[tokio::test]
async fn observer_treats_carriage_return_as_line_boundary() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let command = ProcessSpec::new("/usr/bin/printf").args(["one\\rtwo\\r\\nthree\\n"]);
    let config = ProcessConfig::default().with_io(ProcessIo::observed(ObservedIo::new(
        OutputObserver::new().with_stdout_line({
            let observed = Arc::clone(&observed);
            move |line| observed.lock().push(line.to_string())
        }),
    )));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert_eq!(observed.lock().as_slice(), ["one", "two", "three"]);
}

#[tokio::test]
async fn timeout_escalates_and_marks_result() {
    let command = ProcessSpec::new("/bin/sh").args(["-c", "printf 123456789abcdef >&2; sleep 2"]);
    let signal =
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(10));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal)
        .with_max_output_bytes(8);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();
    assert!(result.timed_out);
    assert!(result.exit_code.is_none() || result.exit_code != Some(0));
    assert!(result.stderr_bytes.len() <= 8);
    assert!(result.stderr_truncated);
}

#[tokio::test]
async fn async_timeout_accepts_successful_sigterm_handler_as_timed_out() {
    let command =
        ProcessSpec::new("/bin/sh").args(["-c", "trap 'exit 42' TERM; while :; do sleep 1; done"]);
    let signal =
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(500));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.timed_out);
    assert_eq!(result.exit_code, Some(42));
    assert!(!result.cancelled);
}

#[tokio::test]
async fn async_timeout_with_direct_child_signalling_marks_result() {
    let command =
        ProcessSpec::new("/bin/sh").args(["-c", "trap '' TERM; while :; do sleep 1; done"]);
    let signal = rskit_process::LifecyclePolicy::default()
        .with_isolate_process_group(false)
        .with_terminate_descendants(false)
        .with_grace_period(Duration::from_millis(10));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.timed_out);
    assert!(!result.cancelled);
}

#[tokio::test]
async fn timeout_does_not_discard_captured_stderr_at_limit() {
    let command = ProcessSpec::new("/bin/sh").args([
        "-c",
        "trap '' TERM; printf 1234567 >&2; while :; do sleep 1; done",
    ]);
    let signal =
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(10));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal)
        .with_max_output_bytes(8);

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();
    assert!(result.timed_out);
    assert_eq!(result.stderr, "1234567p");
    assert!(result.stderr_truncated);
}

#[tokio::test]
async fn argv_only_execution_prevents_shell_injection() {
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "$(echo injected); rm -rf /"]);
    let result = run_with_cancel(
        &command,
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(result.stdout, "$(echo injected); rm -rf /");
}

#[tokio::test]
async fn inherited_mode_does_not_capture_output() {
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "terminal"]);
    let config = ProcessConfig::default().with_io(ProcessIo::inherited(InheritedIo::new()));

    let result = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.success());
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
}

#[tokio::test]
async fn pipe_modes_reject_inherited_stdin() {
    let command = ProcessSpec::new("/bin/cat");
    let config = ProcessConfig::default().with_input(InputPolicy::Inherit);

    let error = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .expect_err("captured mode should reject inherited stdin");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
}

#[tokio::test]
async fn observed_mode_rejects_inherited_stdin() {
    let command = ProcessSpec::new("/bin/cat");
    let config = ProcessConfig::default().with_io(ProcessIo::observed(
        ObservedIo::new(OutputObserver::new()).with_input(InputPolicy::Inherit),
    ));

    let error = run_with_cancel(&command, &config, CancellationToken::new())
        .await
        .expect_err("observed mode should reject inherited stdin");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
}

#[test]
fn blocking_captured_mode_rejects_inherited_stdin() {
    let command = ProcessSpec::new("/bin/cat");
    let config = ProcessConfig::default().with_input(InputPolicy::Inherit);

    let error =
        run(&command, &config).expect_err("blocking captured mode should reject inherited stdin");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
}

#[tokio::test]
async fn process_result_check_reports_failures() {
    let command = ProcessSpec::new("/usr/bin/false");
    let result = run_with_cancel(
        &command,
        &ProcessConfig::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(result.check().is_err());
}

#[test]
fn blocking_run_captures_stdout() {
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "hello"]);
    let result = run(&command, &ProcessConfig::default()).unwrap();

    assert_eq!(result.stdout, "hello");
    assert_eq!(result.exit_code, Some(0));
    assert!(result.success());
}

#[test]
fn blocking_run_with_no_timeout_waits_for_successful_exit() {
    let command = ProcessSpec::new("/usr/bin/printf").args(["%s", "blocking-no-timeout"]);
    let result = run(&command, &ProcessConfig::default().with_timeout(None)).unwrap();

    assert_eq!(result.stdout, "blocking-no-timeout");
    assert_eq!(result.exit_code, Some(0));
    assert!(!result.timed_out);
}

#[test]
fn blocking_run_applies_working_directory_empty_env_and_overrides() {
    let workspace = TestWorkspace::new("blocking-dir-env");
    let dir = workspace.path();
    let result = run(
        &ProcessSpec::new("/bin/sh")
            .arg("-c")
            .arg("printf '%s:%s:%s' \"$PWD\" \"$ONLY_ME\" \"${RSKIT_MISSING-unset}\"")
            .dir(dir)
            .env("ONLY_ME", "present")
            .empty_env(),
        &ProcessConfig::default().with_timeout(None),
    )
    .unwrap();

    assert!(result.success());
    assert!(result.stdout.contains(dir.to_string_lossy().as_ref()));
    assert!(result.stdout.contains(":present:unset"));
}

#[test]
fn blocking_timeout_with_direct_child_signalling_marks_result() {
    let command =
        ProcessSpec::new("/bin/sh").args(["-c", "trap '' TERM; while :; do sleep 1; done"]);
    let signal = rskit_process::LifecyclePolicy::default()
        .with_isolate_process_group(false)
        .with_terminate_descendants(false)
        .with_grace_period(Duration::from_millis(10));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal);

    let result = run(&command, &config).unwrap();

    assert!(result.timed_out);
    assert!(!result.cancelled);
}

#[test]
fn blocking_run_treats_stdin_broken_pipe_as_success() {
    let command = ProcessSpec::new("/usr/bin/true");
    let config =
        ProcessConfig::default().with_input(InputPolicy::Bytes(vec![b'x'; 2 * 1024 * 1024]));

    let result = run(&command, &config).unwrap();

    assert!(result.success());
}

#[test]
fn blocking_run_can_discard_output_without_retaining_capture() {
    let command =
        ProcessSpec::new("/bin/sh").args(["-c", "printf hidden; printf secret-error >&2"]);
    let config = ProcessConfig::default().with_io(ProcessIo::captured(
        rskit_process::CapturedIo::new().with_output(OutputPolicy::observe_only()),
    ));

    let result = run(&command, &config).unwrap();

    assert!(result.success());
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
}

#[test]
fn blocking_inherited_mode_executes_without_capture() {
    let command = ProcessSpec::new("/usr/bin/true");
    let config = ProcessConfig::default()
        .with_io(ProcessIo::inherited(
            InheritedIo::new().with_input(InputPolicy::Closed),
        ))
        .with_timeout(None);

    let result = run(&command, &config).unwrap();

    assert!(result.success());
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
}

#[test]
fn blocking_run_reports_spawn_failure() {
    let error = run(
        &ProcessSpec::new("/definitely/not/rskit-process-missing"),
        &ProcessConfig::default(),
    )
    .unwrap_err();

    assert_eq!(error.code(), ErrorCode::NotFound);
    assert!(error.to_string().contains("failed to spawn process"));
}

#[test]
fn blocking_run_drains_output_while_writing_stdin() {
    let stdin = vec![b'x'; 2 * 1024 * 1024];
    let command = ProcessSpec::new("/bin/sh").args([
        "-c",
        "dd if=/dev/zero bs=1024 count=256 2>/dev/null; cat >/dev/null; printf done >&2",
    ]);
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_secs(2)))
        .with_input(InputPolicy::Bytes(stdin))
        .with_max_output_bytes(1024);

    let result = run(&command, &config).unwrap();

    assert!(result.success());
    assert!(result.stdout_truncated);
    assert_eq!(result.stderr, "done");
}

#[test]
fn blocking_run_preserves_nonzero_exit_code() {
    let command = ProcessSpec::new("/usr/bin/false");
    let result = run(&command, &ProcessConfig::default()).unwrap();

    assert_eq!(result.exit_code, Some(1));
    assert!(result.check().is_err());
}

#[test]
fn blocking_timeout_does_not_discard_captured_stderr_at_limit() {
    let command = ProcessSpec::new("/bin/sh").args([
        "-c",
        "trap '' TERM; printf 1234567 >&2; while :; do sleep 1; done",
    ]);
    let signal =
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(10));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal)
        .with_max_output_bytes(8);

    let result = run(&command, &config).unwrap();
    assert!(result.timed_out);
    assert_eq!(result.stderr, "1234567p");
    assert!(result.stderr_truncated);
}

#[test]
fn blocking_timeout_accepts_successful_sigterm_handler_as_timed_out() {
    let command =
        ProcessSpec::new("/bin/sh").args(["-c", "trap 'exit 42' TERM; while :; do sleep 1; done"]);
    let signal =
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(500));
    let config = ProcessConfig::default()
        .with_timeout(Some(Duration::from_millis(50)))
        .with_lifecycle_policy(signal);

    let result = run(&command, &config).unwrap();

    assert!(result.timed_out);
    assert_eq!(result.exit_code, Some(42));
    assert!(!result.cancelled);
}

#[tokio::test]
async fn cancellation_terminates_process() {
    let command = ProcessSpec::new("/bin/sleep").arg("2");
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = run_with_cancel(&command, &ProcessConfig::default(), cancel)
        .await
        .unwrap();
    assert!(result.cancelled);
}

#[tokio::test]
async fn async_drain_does_not_hang_when_a_descendant_holds_the_pipe() {
    // The shell prints `hello`, backgrounds a long `sleep` that inherits the
    // stdout pipe, then exits 0. The parent exits immediately but the write end
    // of the pipe stays open because the grandchild holds it. Without a bounded
    // drain the reader would block for the grandchild's whole lifetime; the
    // bounded drain must abort the reader after the grace period and still
    // return the `hello` that was captured before the child exited.
    let command = ProcessSpec::new("/bin/sh").args(["-c", "sleep 30 & printf hello; exit 0"]);
    let config = ProcessConfig::default().with_lifecycle_policy(
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(200)),
    );

    let start = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_with_cancel(&command, &config, CancellationToken::new()),
    )
    .await
    .expect("bounded drain must not hang on a surviving descendant")
    .unwrap();

    assert!(
        start.elapsed() < Duration::from_secs(3),
        "drain returned promptly instead of waiting for the grandchild"
    );
    assert_eq!(result.stdout, "hello");
    assert_eq!(result.exit_code, Some(0));
}

#[test]
fn blocking_drain_does_not_hang_when_a_descendant_holds_the_pipe() {
    let command = ProcessSpec::new("/bin/sh").args(["-c", "sleep 30 & printf hello; exit 0"]);
    let config = ProcessConfig::default().with_lifecycle_policy(
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(200)),
    );

    let start = std::time::Instant::now();
    let result = run(&command, &config).unwrap();

    assert!(
        start.elapsed() < Duration::from_secs(3),
        "blocking drain returned promptly instead of waiting for the grandchild"
    );
    assert_eq!(result.stdout, "hello");
    assert_eq!(result.exit_code, Some(0));
}

fn recording_observer() -> (OutputObserver, Arc<Mutex<Vec<u8>>>) {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let delivered = Arc::clone(&observed);
    let observer = OutputObserver::new().with_stdout_bytes(move |bytes| {
        delivered.lock().extend_from_slice(&bytes);
        async { Ok(()) }
    });
    (observer, observed)
}

#[tokio::test]
async fn an_owned_descendant_holding_the_observed_pipe_is_ended_so_delivery_completes() {
    let (observer, observed) = recording_observer();
    let config = ProcessConfig::default()
        .with_io(ProcessIo::observed(ObservedIo::new(observer)))
        .with_lifecycle_policy(
            rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(200)),
        );
    let start = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_with_cancel(
            &ProcessSpec::new("/bin/sh").args(["-c", "sleep 30 & printf hello; exit 0"]),
            &config,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("observed drain must remain bounded")
    .expect("the owned group is ended, so every byte is delivered");
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(&*observed.lock(), b"hello");
}

#[tokio::test]
async fn an_unowned_descendant_holding_the_observed_pipe_reports_incomplete_output() {
    let (observer, observed) = recording_observer();
    let config = ProcessConfig::default()
        .with_io(ProcessIo::observed(ObservedIo::new(observer)))
        .with_lifecycle_policy(
            rskit_process::LifecyclePolicy::default()
                .with_grace_period(Duration::from_millis(200))
                .with_terminate_descendants(false),
        );
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        run_with_cancel(
            &ProcessSpec::new("/bin/sh").args(["-c", "sleep 3 & printf hello; exit 0"]),
            &config,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("observed drain must remain bounded")
    .expect_err("an open pipe cannot prove complete observed output");
    assert_eq!(error.code(), ErrorCode::Timeout);
    assert_eq!(&*observed.lock(), b"hello");
}

#[tokio::test]
async fn a_shared_supervisor_keeps_a_descendant_that_released_the_pipes() {
    let workspace = TestWorkspace::new("detached-output");
    let marker = workspace.path().join("alive");
    let script = format!(
        "(sleep 1; touch '{}') >/dev/null 2>&1 & printf hello; exit 0",
        marker.display()
    );
    let policy =
        rskit_process::LifecyclePolicy::default().with_grace_period(Duration::from_millis(200));
    let supervisor = rskit_process::ProcessSupervisor::new(policy);
    let (observer, observed) = recording_observer();
    let config = ProcessConfig::default()
        .with_io(ProcessIo::observed(ObservedIo::new(observer)))
        .with_lifecycle_policy(policy);
    let result = rskit_process::run_with_cancel_supervised(
        &supervisor,
        &ProcessSpec::new("/bin/sh").args(["-c", script.as_str()]),
        &config,
        CancellationToken::new(),
    )
    .await
    .expect("released pipes do not block delivery");
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(&*observed.lock(), b"hello");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !marker.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        marker.exists(),
        "a descendant that released the pipes keeps running"
    );
}
