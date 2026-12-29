# rskit Usage Examples

A tour of common rskit patterns. For per-crate details, see each crate's own `README.md`.

## Hello, lifecycle

```rust,no_run
use rskit_bootstrap::AppBuilder;
use rskit_config::{AppConfig, ServiceConfig};
use rskit_errors::AppResult;

// Also depend on `validator = { version = "0.21", features = ["derive"] }`.
#[derive(Debug, Default, serde::Deserialize, validator::Validate)]
struct MyConfig {
    #[serde(default)]
    service: ServiceConfig,
}

impl AppConfig for MyConfig {
    fn apply_defaults(&mut self) {}

    fn service_config(&self) -> &ServiceConfig {
        &self.service
    }
}

#[tokio::main]
async fn main() -> AppResult<()> {
    let config = MyConfig::default();

    AppBuilder::new(config)
        .build()?
        .before_start(|_cancel| async move {
            println!("Starting.");
            Ok(())
        })
        .after_start(|_cancel| async move {
            println!("Ready.");
            Ok(())
        })
        .run()
        .await
}
```

## Resilient HTTP call

```rust,no_run
use rskit_errors::AppResult;
use rskit_resilience::{CbConfig, CircuitBreaker, ConstantBackoff, RetryPolicy};
use std::time::Duration;

async fn call_external_service() -> AppResult<String> {
    Ok("ok".to_string())
}

#[tokio::main]
async fn main() -> AppResult<()> {
    let cb = CircuitBreaker::new(CbConfig::default())?;
    let retry = RetryPolicy::new()
        .with_max_attempts(3)
        .with_constant_backoff(ConstantBackoff::new(Duration::from_millis(100)));

    let result = retry.execute(|| async {
        cb.execute(|| async { call_external_service().await }).await
    }).await.map_err(|err| {
        let attempts = err.attempts as u64;
        err.last_error.with_detail("retry_attempts", attempts)
    })?;

    assert_eq!(result, "ok");
    Ok(())
}
```

## Stream pipeline

```rust,no_run
use futures::StreamExt;
use rskit_stream::{RskitStreamExt, from_slice};

#[tokio::main]
async fn main() -> rskit_errors::AppResult<()> {
    let results = from_slice(vec![1u32, 2, 3, 4, 5])
        .rfilter(|&n| n % 2 == 0)
        .rmap(|n| async move { Ok::<_, rskit_errors::AppError>(n * 10) })
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    assert_eq!(results, vec![20, 40]);
    Ok(())
}
```

## Worker pool

```rust,no_run
use rskit_errors::AppResult;
use rskit_worker::{Event, Handler, Pool, PoolConfig};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct MyHandler;

#[async_trait::async_trait]
impl Handler<String, String> for MyHandler {
    async fn handle(
        &self,
        input: String,
        _emit: mpsc::Sender<Event<String>>,
        _cancel: CancellationToken,
    ) -> AppResult<String> {
        Ok(input.to_uppercase())
    }
}

#[tokio::main]
async fn main() -> AppResult<()> {
    let pool = Pool::new(Arc::new(MyHandler), PoolConfig::new("demo"));
    let handle = pool.submit("hello".to_string()).await?;
    let result = handle.result().await?;
    assert_eq!(result, "HELLO");
    Ok(())
}
```

## Errors — typed codes + tonic interop

```rust,no_run
use rskit_errors::{AppError, ErrorCode};
use rskit_grpc::{app_error_to_status, error_code_to_grpc_code};

fn main() {
    let cause = std::io::Error::other("connection reset");
    let err = AppError::not_found("user", Some("user-1"))
        .with_detail("tenant", "tenant-1")
        .with_cause(cause);

    let http_status = match err.code() {
        ErrorCode::NotFound => 404,
        ErrorCode::Unauthorized => 401,
        ErrorCode::RateLimited => 429,
        _ => 500,
    };
    assert_eq!(http_status, 404);

    let status = app_error_to_status(&err);
    assert_eq!(status.code(), error_code_to_grpc_code(ErrorCode::NotFound));
}
```

## Resilience as Tower layers

```rust,no_run
use rskit_resilience::{CbConfig, CircuitBreaker, CircuitBreakerLayer, RetryLayer, RetryPolicy};
use tower::{ServiceBuilder, ServiceExt};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let breaker = CircuitBreaker::new(CbConfig::new("backend"))?;
    let service = ServiceBuilder::new()
        .layer(CircuitBreakerLayer::new(breaker))
        .layer(RetryLayer::new(RetryPolicy::new().with_max_attempts(3)))
        .service(tower::service_fn(|name: String| async move {
            Ok::<_, rskit_errors::AppError>(format!("hello {name}"))
        }));

    let greeting = service.oneshot("rskit".to_string()).await;
    assert!(greeting.is_ok());
    Ok(())
}
```

## Config loading order

```text
1. Programmatic defaults            ← lowest priority
2. TOML file (optional)
3. Profile .env file (required when `with_profile` is enabled)
4. .env file (optional, dotenvy)
5. Adapter sources
6. APP__SECTION__KEY env vars
7. Programmatic overrides           ← highest priority
```

```rust,no_run
use rskit_config::{AppConfig, ConfigLoader, ServiceConfig};
use serde::Deserialize;
use validator::Validate;

#[derive(Deserialize, Validate)]
struct Config {
    #[serde(default)]
    service: ServiceConfig,
    #[validate(range(min = 1, max = 65535))]
    port: u16,
}

impl AppConfig for Config {
    fn apply_defaults(&mut self) {
        if self.port == 0 {
            self.port = 50051;
        }
    }

    fn service_config(&self) -> &ServiceConfig {
        &self.service
    }
}

fn main() -> rskit_errors::AppResult<()> {
    let cfg: Config = ConfigLoader::app()
        .with_config_file("config/app.toml")
        .with_env_prefix("MYAPP")
        .load_app()?;
    assert!((1..=65535).contains(&cfg.port));
    Ok(())
}
```

## Pipeline operators

All operators are lazy and non-allocating where possible.

| Operator | Description |
|---|---|
| `rmap` / `rflatmap` | Async map / flat-map |
| `rfilter` | Async predicate filter |
| `rtap` | Side-effect without transforming |
| `rreduce` | Fold to a single value |
| `rparallel` | Bounded concurrent execution |
| `rfan_out` | Broadcast item to N async functions |
| `rbatch` | Collect N items into a `Vec` |
| `rdebounce` | Suppress rapid bursts; emit last after quiet period |
| `rthrottle` | Emit at most once per interval |
| `rtumbling_window` | Fixed non-overlapping time windows |
| `rsliding_window` | Overlapping time windows |
