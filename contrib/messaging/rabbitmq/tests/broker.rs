//! Round trips against a live broker. Run with `RSKIT_RABBITMQ_URI=amqp://127.0.0.1:5672/%2f cargo test -p rskit-messaging-rabbitmq --test broker -- --ignored`.

use std::sync::Arc;
use std::time::Duration;

use lapin::options::{ExchangeDeclareOptions, ExchangeDeleteOptions, QueueDeleteOptions};
use lapin::types::FieldTable;
use lapin::{Connection, ConnectionProperties, ExchangeKind};
use rskit_errors::ErrorCode;
use rskit_messaging::{Message, MessageConsumer, MessageProducer, MessagingRegistry};
use rskit_messaging_rabbitmq::{Config, register};

fn uri() -> String {
    std::env::var("RSKIT_RABBITMQ_URI").expect("RSKIT_RABBITMQ_URI names a test broker")
}

type Adapter = (
    Arc<dyn MessageProducer<Vec<u8>>>,
    Arc<dyn MessageConsumer<Vec<u8>>>,
);

fn adapter(exchange: &str, queue_prefix: &str) -> Adapter {
    let config = Config {
        uri: uri(),
        exchange: exchange.to_string(),
        queue_prefix: queue_prefix.to_string(),
        allow_insecure_dev: true,
        ..Config::default()
    };
    let base = config.base.clone();
    let mut registry = MessagingRegistry::<Vec<u8>>::new();
    register(&mut registry, config).unwrap();
    (
        registry.producer(&base).unwrap(),
        registry.consumer(&base).unwrap(),
    )
}

async fn declare_exchange(name: &str) -> lapin::Channel {
    let connection = Connection::connect(&uri(), ConnectionProperties::default())
        .await
        .unwrap();
    let channel = connection.create_channel().await.unwrap();
    channel
        .exchange_declare(
            name.into(),
            ExchangeKind::Direct,
            ExchangeDeclareOptions {
                auto_delete: true,
                ..ExchangeDeclareOptions::default()
            },
            FieldTable::default(),
        )
        .await
        .unwrap();
    channel
}

fn unique(name: &str) -> String {
    format!("{name}-{}", std::process::id())
}

#[tokio::test]
#[ignore = "requires a RabbitMQ broker"]
async fn a_named_exchange_delivers_to_subscribers_under_the_subscribed_topic() {
    let exchange = unique("rskit-routing");
    let channel = declare_exchange(&exchange).await;
    let (producer, consumer) = adapter(&exchange, "svc.");
    let topic = unique("orders");

    consumer.subscribe(&[topic.as_str()]).await.unwrap();
    producer
        .send(Message::new(&topic, b"created".to_vec()))
        .await
        .unwrap();
    let received = consumer.recv(Duration::from_secs(5)).await.unwrap();

    assert_eq!(received.topic, topic);
    assert_eq!(received.payload, b"created");
    consumer.close().await.unwrap();
    producer.close().await.unwrap();
    channel
        .queue_delete(format!("svc.{topic}").into(), QueueDeleteOptions::default())
        .await
        .unwrap();
    channel
        .exchange_delete(exchange.as_str().into(), ExchangeDeleteOptions::default())
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires a RabbitMQ broker"]
async fn an_unroutable_message_is_an_error_and_a_closed_channel_is_replaced() {
    let exchange = unique("rskit-missing");
    let (producer, _) = adapter(&exchange, "");
    let topic = unique("payments");

    // Publishing to a missing exchange makes the broker close the channel.
    producer
        .send(Message::new(&topic, b"one".to_vec()))
        .await
        .unwrap_err();
    let channel = declare_exchange(&exchange).await;

    let error = producer
        .send(Message::new(&topic, b"two".to_vec()))
        .await
        .unwrap_err();

    assert_eq!(error.code(), ErrorCode::NotFound, "{error}");
    producer.close().await.unwrap();
    channel
        .exchange_delete(exchange.as_str().into(), ExchangeDeleteOptions::default())
        .await
        .ok();
}
