# rskit-discovery — Service Discovery

Service discovery with registry and load balancing strategies.

[![CI](https://github.com/kbukum/rskit/actions/workflows/ci.yml/badge.svg)](https://github.com/kbukum/rskit/actions/workflows/ci.yml) [![crates.io](https://img.shields.io/crates/v/rskit-discovery.svg)](https://crates.io/crates/rskit-discovery) [![docs.rs](https://docs.rs/rskit-discovery/badge.svg)](https://docs.rs/rskit-discovery) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/kbukum/rskit/blob/main/LICENSE) [![MSRV: 1.97](https://img.shields.io/badge/MSRV-1.97-orange.svg)](https://github.com/kbukum/rskit/blob/main/core/Cargo.toml)

## Features

- `Discovery` trait — resolve service instances by name
- `Registry` trait — register / deregister instances
- `ServiceInstance` with id, address, port, health, tags, and metadata
- Load balancers: `RoundRobin`, `Random`, `LeastConnections`
- `InMemoryDiscovery` for testing
- Optional Consul backend (feature-gated) using the shared hardened HTTP client

## Usage

```toml
[dependencies]
rskit-discovery = "0.2.0-alpha.4"
```

```rust
use rskit_discovery::{
    HealthState, InMemoryDiscovery, ServiceInstance, Discovery, Registry,
    LoadBalancer, RoundRobin,
};

async fn example() {
    let disco = InMemoryDiscovery::new();

    let inst = ServiceInstance::new("api-1", "api", "10.0.0.1", 8080)
        .with_health(HealthState::Healthy);
    disco.register(&inst).await.unwrap();

    let instances = disco.resolve("api").await.unwrap();
    let lb = RoundRobin::new();
    let pick = lb.pick(&instances);
    println!("routed to {:?}", pick.map(|i| i.endpoint()));
}
```

## Consul transport behavior

The optional Consul backend builds on `rskit-httpclient` and connects over HTTPS, verified against the system trust store or `discovery.tls.ca_file`. Set `scheme = "http"` only for a trusted local agent, because the ACL token is then sent in clear text. Requests use a bounded timeout that exceeds the blocking-query wait interval, do not follow redirects, and allow-list only the configured Consul host.

## See Also

[Main repository README](https://github.com/kbukum/rskit)
