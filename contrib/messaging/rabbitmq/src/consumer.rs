use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use lapin::options::BasicConsumeOptions;
use lapin::types::{AMQPValue, FieldTable};
use lapin::{BasicProperties, Channel, Connection};
use parking_lot::Mutex as SyncMutex;
use rskit_errors::AppResult;
use rskit_messaging::{
    BrokerConfigExt, DeliveryBuffer, Event, EventConsumer, Message, MessageConsumer,
};
use tracing::debug;

use crate::Config;
use crate::config::queue_for;
use crate::connection::{bind_queue, configure_qos, connect, declare_queue};
use crate::error::{channel_failed, consume_failed};

/// RabbitMQ-backed message consumer.
pub(crate) struct RabbitMqConsumer {
    config: Config,
    pub(crate) buffer: DeliveryBuffer<Vec<u8>>,
    pub(crate) subscriptions: SyncMutex<Vec<RabbitMqSubscription>>,
}

/// Keeps a subscription's connection and channels open while its streams are forwarded.
pub(crate) struct RabbitMqSubscription {
    _connection: Connection,
    _channels: Vec<Channel>,
}

impl RabbitMqConsumer {
    /// Create a consumer that connects lazily on subscribe.
    pub(crate) fn new(config: Config) -> AppResult<Self> {
        config.validate()?;
        let buffer = DeliveryBuffer::new("RabbitMQ", config.subscription_buffer);
        Ok(Self {
            config,
            buffer,
            subscriptions: SyncMutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl MessageConsumer<Vec<u8>> for RabbitMqConsumer {
    async fn subscribe(&self, topics: &[&str]) -> AppResult<()> {
        if topics.is_empty() {
            return Ok(());
        }

        let connection = connect(&self.config).await?;
        let mut consumers = Vec::with_capacity(topics.len());
        let mut channels = Vec::with_capacity(topics.len());

        for topic in topics {
            let queue = queue_for(&self.config, topic)?;
            let channel = connection.create_channel().await.map_err(channel_failed)?;
            if self.config.declare_queues {
                declare_queue(&channel, &queue, self.config.durable_queues).await?;
                if !self.config.exchange.is_empty() {
                    bind_queue(&channel, &queue, &self.config.exchange).await?;
                }
            }
            configure_qos(&channel, self.config.effective_prefetch_count()?).await?;
            let consumer = channel
                .basic_consume(
                    queue.as_str().into(),
                    self.config.consumer_tag.as_str().into(),
                    BasicConsumeOptions {
                        no_ack: self.config.effective_auto_ack(),
                        ..BasicConsumeOptions::default()
                    },
                    FieldTable::default(),
                )
                .await
                .map_err(consume_failed)?;
            consumers.push((queue, consumer));
            channels.push(channel);
        }

        for (queue, consumer) in consumers {
            let prefix = self.config.queue_prefix.clone();
            self.buffer.forward(
                queue,
                consumer
                    .map(move |delivery| delivery.map(|delivery| message_from(delivery, &prefix))),
            );
        }

        self.subscriptions.lock().push(RabbitMqSubscription {
            _connection: connection,
            _channels: channels,
        });

        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> AppResult<Message<Vec<u8>>> {
        self.buffer.recv(timeout).await
    }

    async fn close(&self) -> AppResult<()> {
        self.buffer.close().await;
        self.subscriptions.lock().clear();
        Ok(())
    }
}

#[async_trait]
impl EventConsumer for RabbitMqConsumer {
    async fn subscribe(&self, topics: &[&str]) -> AppResult<()> {
        MessageConsumer::subscribe(self, topics).await
    }

    async fn recv_event(&self, timeout: Duration) -> AppResult<Event> {
        let msg = MessageConsumer::recv(self, timeout).await?;
        Event::from_json(&msg.payload)
    }
}

/// The delivered message, with the topic a producer would publish it to (the routing key without `queue_prefix`).
pub(crate) fn message_from(
    delivery: lapin::message::Delivery,
    queue_prefix: &str,
) -> Message<Vec<u8>> {
    let routing_key = delivery.routing_key.as_str();
    let topic = routing_key
        .strip_prefix(queue_prefix)
        .unwrap_or(routing_key);
    let mut msg = Message::new(topic, delivery.data);
    msg.headers = headers_from(&delivery.properties);
    msg
}

/// String headers carried by `properties`; non-textual values that have no faithful string form are skipped.
pub(crate) fn headers_from(properties: &BasicProperties) -> HashMap<String, String> {
    let Some(table) = properties.headers() else {
        return HashMap::new();
    };
    table
        .inner()
        .iter()
        .filter_map(|(name, value)| {
            let value = match value {
                AMQPValue::LongString(value) => {
                    String::from_utf8_lossy(value.as_bytes()).into_owned()
                }
                AMQPValue::ShortString(value) => value.to_string(),
                AMQPValue::Boolean(value) => value.to_string(),
                AMQPValue::ShortShortInt(value) => value.to_string(),
                AMQPValue::ShortShortUInt(value) => value.to_string(),
                AMQPValue::ShortInt(value) => value.to_string(),
                AMQPValue::ShortUInt(value) => value.to_string(),
                AMQPValue::LongInt(value) => value.to_string(),
                AMQPValue::LongUInt(value) => value.to_string(),
                AMQPValue::LongLongInt(value) => value.to_string(),
                other => {
                    debug!(header = %name, kind = ?other, "skipping non-textual RabbitMQ header");
                    return None;
                }
            };
            Some((name.to_string(), value))
        })
        .collect()
}
