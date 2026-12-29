use std::convert::Infallible;
use std::time::Duration;

use async_nats::Client;
use async_trait::async_trait;
use futures_util::StreamExt;
use rskit_errors::AppResult;
use rskit_messaging::{
    BrokerConfigExt, DeliveryBuffer, Event, EventConsumer, Message, MessageConsumer,
};
use tokio::sync::Mutex;

use crate::Config;
use crate::config::{subject_for, validate_subject};
use crate::connection::connect;
use crate::error::{nats_connect_error, nats_subscribe_error};

/// NATS-backed message consumer.
pub(crate) struct NatsConsumer {
    config: Config,
    client: Mutex<Option<Client>>,
    pub(crate) buffer: DeliveryBuffer<Vec<u8>>,
}

impl NatsConsumer {
    /// Create a consumer that connects lazily when subscribing.
    pub(crate) fn new(config: Config) -> AppResult<Self> {
        config.validate()?;
        let buffer = DeliveryBuffer::new("NATS", config.subscription_buffer);
        Ok(Self {
            config,
            client: Mutex::new(None),
            buffer,
        })
    }

    async fn client(&self) -> AppResult<Client> {
        let mut guard = self.client.lock().await;
        if let Some(client) = guard.as_ref() {
            return Ok(client.clone());
        }
        let client = connect(&self.config).await.map_err(nats_connect_error)?;
        *guard = Some(client.clone());
        drop(guard);
        Ok(client)
    }
}

#[async_trait]
impl MessageConsumer<Vec<u8>> for NatsConsumer {
    async fn subscribe(&self, topics: &[&str]) -> AppResult<()> {
        if topics.is_empty() {
            return Ok(());
        }
        let client = self.client().await?;
        for topic in topics {
            validate_subject("NATS subject", topic)?;
            let subject = subject_for(&self.config, topic)?;
            let subscriber = if let Some(queue_group) = self.config.base.consumer_group.as_ref() {
                client.queue_subscribe(subject, queue_group.clone()).await
            } else {
                client.subscribe(subject).await
            }
            .map_err(nats_subscribe_error)?;
            self.buffer.forward(
                *topic,
                subscriber.map(|delivered| Ok::<_, Infallible>(message_from(delivered))),
            );
        }
        Ok(())
    }

    async fn recv(&self, timeout: Duration) -> AppResult<Message<Vec<u8>>> {
        self.buffer.recv(timeout).await
    }

    async fn close(&self) -> AppResult<()> {
        self.buffer.close().await;
        self.client.lock().await.take();
        Ok(())
    }
}

#[async_trait]
impl EventConsumer for NatsConsumer {
    async fn subscribe(&self, topics: &[&str]) -> AppResult<()> {
        MessageConsumer::subscribe(self, topics).await
    }

    async fn recv_event(&self, timeout: Duration) -> AppResult<Event> {
        let msg = MessageConsumer::recv(self, timeout).await?;
        Event::from_json(&msg.payload)
    }
}

pub(crate) fn message_from(delivered: async_nats::Message) -> Message<Vec<u8>> {
    let mut msg = Message::new(delivered.subject.to_string(), Vec::from(delivered.payload));
    if let Some(headers) = &delivered.headers {
        for (name, values) in headers.iter() {
            if let Some(value) = values.last() {
                msg = msg.with_header(name.to_string(), value.as_str());
            }
        }
    }
    msg
}
