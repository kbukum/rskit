//! `init_logging` installs one process-wide subscriber. It has its own test binary because that install cannot be undone.

use rskit_logging::{LogOutput, LoggingConfig, init_logging};

#[test]
fn init_logging_captures_events_from_every_thread() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.log");
    let cfg = LoggingConfig {
        output: LogOutput::File {
            path: path.to_string_lossy().into_owned(),
        },
        ..LoggingConfig::default()
    };

    let _guard = init_logging(&cfg).unwrap();
    std::thread::spawn(|| tracing::info!("from another thread"))
        .join()
        .unwrap();

    let output = std::fs::read_to_string(&path).unwrap();
    assert!(output.contains("from another thread"), "output: {output}");
    assert!(
        init_logging(&cfg).is_err(),
        "a second install must be reported"
    );
}
