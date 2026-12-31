# rskit-messaging-rabbitmq

RabbitMQ adapter for `rskit-messaging`.

This crate provides explicit, side-effect-free registration of RabbitMQ producer and consumer factories for `Vec<u8>` payloads. It keeps AMQP dependencies out of `rskit-messaging` core; applications opt in by depending on this crate and calling `register` during composition.

```rust,ignore
use rskit_messaging::MessagingRegistry;
use rskit_messaging_rabbitmq::{Config, register};

let mut registry = MessagingRegistry::<Vec<u8>>::new();
register(&mut registry, Config::default())?;
```

The generic `MessageConsumer` API currently uses auto-acknowledged, at-most-once delivery. `Config::validate` requires `commit_strategy=auto`, `auto_ack=true`, and DLQ disabled; use middleware or a future ack-capable consumer API for retries, post-handler acknowledgements, or DLQ routing.

## Routing and publishing

- Topics map to queues named `queue_prefix` + topic, and received messages carry the topic without the prefix.
- With the default exchange, publishers and consumers declare that queue. With a named `exchange`, which must already exist, subscribers declare the queue and bind it with the queue name as routing key.
- Publishes are mandatory and wait for the broker's confirmation, so a message no queue receives is an error. With a named exchange, subscribe before publishing. A channel the broker closed is replaced on the next publish.
- Messages are persistent when `durable_queues` is set.

The `broker` integration tests run against a live RabbitMQ: `RSKIT_RABBITMQ_URI=amqp://127.0.0.1:5672/%2f cargo test --manifest-path contrib/Cargo.toml -p rskit-messaging-rabbitmq --test broker -- --ignored`.
