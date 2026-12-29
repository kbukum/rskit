//! `SIGTERM` shuts the app down gracefully. It has its own test binary because the signal reaches the whole process.
#![cfg(unix)]
#![allow(missing_docs)]

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rskit_bootstrap::AppBuilder;
use rskit_config::{AppConfig, ServiceConfig};
use tokio::sync::Notify;

#[derive(Debug, Default, serde::Deserialize)]
struct TestConfig {
    #[serde(default)]
    service: ServiceConfig,
}

impl rskit_validation::Validate for TestConfig {
    fn validate(&self) -> Result<(), validator::ValidationErrors> {
        rskit_validation::Validate::validate(&self.service)
    }
}

impl AppConfig for TestConfig {
    fn apply_defaults(&mut self) {}

    fn service_config(&self) -> &ServiceConfig {
        &self.service
    }
}

#[tokio::test]
async fn sigterm_stops_the_app_gracefully() {
    let ready = Arc::new(Notify::new());
    let stopped = Arc::new(AtomicBool::new(false));
    let app = AppBuilder::new(TestConfig::default())
        .ready({
            let ready = Arc::clone(&ready);
            move |_| {
                let ready = Arc::clone(&ready);
                async move {
                    ready.notify_one();
                    Ok(())
                }
            }
        })
        .after_stop({
            let stopped = Arc::clone(&stopped);
            move |token| {
                let stopped = Arc::clone(&stopped);
                async move {
                    stopped.store(token.is_cancelled(), Ordering::SeqCst);
                    Ok(())
                }
            }
        })
        .build()
        .unwrap();

    let running = tokio::spawn(app.run());
    ready.notified().await;
    let status = Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("SIGTERM must stop the app")
        .unwrap()
        .unwrap();
    assert!(
        stopped.load(Ordering::SeqCst),
        "stop hooks must see a cancelled shutdown token"
    );
}
