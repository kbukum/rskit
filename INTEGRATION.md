# Integration patterns

How crates compose for common service problems. Every example compiles as part of the test suite (`examples/doc-examples`). Snippets depend on the individual crates; the `rskit-suite` facade re-exports the same types.

## Server registered in discovery

`DiscoveryServer` (feature `server` of `rskit-discovery`) wraps any `Component`, registering it on start and deregistering it on stop. Swap `InMemoryDiscovery` for `ConsulDiscovery` in production.

```rust,no_run
use std::collections::HashMap;
use std::sync::Arc;

use rskit_component::Component;
use rskit_discovery::{DiscoveryServer, HealthState, InMemoryDiscovery, ServiceInstance};
use rskit_errors::AppResult;
use rskit_server::{HttpServerBuilder, HttpServerConfig};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> AppResult<()> {
    let server = HttpServerBuilder::new(HttpServerConfig::default(), CancellationToken::new()).build()?;
    let instance = ServiceInstance {
        id: "payments-1".into(),
        name: "payments".into(),
        address: "127.0.0.1".into(),
        port: 8080,
        protocol: "http".into(),
        tags: vec!["v1".into()],
        metadata: HashMap::new(),
        health: HealthState::Unknown,
        weight: 1,
        last_seen: None,
    };
    let service = DiscoveryServer::new(
        "payments-discovery".into(),
        Arc::new(server),
        Arc::new(InMemoryDiscovery::new()),
        instance,
    );

    service.start().await?;
    tokio::signal::ctrl_c().await.ok();
    service.stop().await
}
```

## Message handling with a middleware stack

Middleware composes around a `MessageHandler`; the first layer added is outermost.

```rust,no_run
use std::sync::Arc;

use rskit_errors::AppResult;
use rskit_messaging::middleware::{CircuitBreakerConfig, RetryConfig, circuit_breaker, retry};
use rskit_messaging::{Message, MessageHandler, StackBuilder};

struct OrderHandler;

#[async_trait::async_trait]
impl MessageHandler<String> for OrderHandler {
    async fn handle(&self, message: Message<String>) -> AppResult<()> {
        println!("processing {}", message.payload);
        Ok(())
    }
}

#[tokio::main]
async fn main() -> AppResult<()> {
    let handler = StackBuilder::new(Arc::new(OrderHandler))
        .with(circuit_breaker(CircuitBreakerConfig::default())?)
        .with(retry(RetryConfig::new().with_max_attempts(3)))
        .build();

    handler.handle(Message::new("orders.created", "order-1".to_string())).await
}
```

## Publishing domain events

`EventPublisher` wraps any `EventProducer` and builds the envelope (ID, type, source, timestamp). Use the in-memory broker in tests and a `contrib/messaging` adapter in production.

```rust,no_run
use rskit_errors::AppResult;
use rskit_messaging::{EventPublisher, InMemoryBroker};
use serde::Serialize;

#[derive(Serialize)]
struct OrderCreated {
    order_id: String,
}

#[tokio::main]
async fn main() -> AppResult<()> {
    let broker = InMemoryBroker::<serde_json::Value>::new(64);
    let publisher = EventPublisher::new(broker.producer(), "order-service");
    let event = OrderCreated { order_id: "order-1".into() };

    publisher.publish("orders.created", "order.created.v1", &event).await?;
    // A partition key keeps one customer's events ordered.
    publisher.publish_keyed("orders.created", "order.created.v1", &event, "customer-1").await
}
```

## gRPC channel through discovery

`DiscoveryChannel` (features `client` and `discovery` of `rskit-grpc`) resolves a service name and yields a tonic `Channel` for your generated client.

```rust,no_run
use std::sync::Arc;

use rskit_discovery::InMemoryDiscovery;
use rskit_errors::AppResult;
use rskit_grpc::{DiscoveryChannel, GrpcClientConfig};

#[tokio::main]
async fn main() -> AppResult<()> {
    let discovery = Arc::new(InMemoryDiscovery::new());
    let channel = DiscoveryChannel::new(discovery, "analysis", GrpcClientConfig::new("analysis:50051"));

    let _transport = channel.channel().await?;
    Ok(())
}
```

## HTTP client with resilience

Compose the policy in `rskit-resilience`, then inject it into the client.

```rust,no_run
use std::time::Duration;

use rskit_errors::AppResult;
use rskit_httpclient::{HttpClient, HttpClientConfig};
use rskit_resilience::{CbConfig, ConstantBackoff, Policy, RetryPolicy};

#[tokio::main]
async fn main() -> AppResult<()> {
    let policy = Policy::new()
        .with_timeout(Duration::from_secs(10))
        .with_circuit_breaker(CbConfig::new("external-api").with_max_failures(5))?
        .with_retry(
            RetryPolicy::new()
                .with_max_attempts(3)
                .with_constant_backoff(ConstantBackoff::new(Duration::from_millis(100))),
        );
    let config = HttpClientConfig::new()
        .with_base_url("https://api.example.com")
        .with_resilience_policy(policy);

    let response = HttpClient::new(config)?.get("/users/123").await?;
    let status = response.status;
    println!("{status} {}", response.text()?);
    Ok(())
}
```

## Subprocesses with timeouts

`rskit-process` runs argv directly (no shell), enforces the timeout, and reports failures as `AppError`.

```rust,no_run
use std::time::Duration;

use rskit_errors::AppResult;
use rskit_process::{ProcessConfig, ProcessSpec, run_with_cancel};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> AppResult<()> {
    let spec = ProcessSpec::new("ffmpeg").args(["-i", "input.mp4", "-vf", "scale=1280:720", "output.mp4"]);
    let config = ProcessConfig::default().with_timeout(Some(Duration::from_secs(30)));

    let result = run_with_cancel(&spec, &config, CancellationToken::new()).await?;
    println!("exit code {:?}", result.exit_code);
    Ok(())
}
```
