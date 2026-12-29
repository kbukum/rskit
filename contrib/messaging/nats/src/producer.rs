use std::collections::HashMap;
use std::time::Duration;

use async_nats::{Client, HeaderMap, HeaderName, HeaderValue};
use async_trait::async_trait;
use bytes::Bytes;
use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_messaging::{BrokerConfigExt, Event, EventProducer, Message, MessageProducer};
use tokio::sync::Mutex;
use tracing::debug;

use crate::Config;
use crate::config::{subject_for, validate_subject};
use crate::connection::connect;
use crate::error::{
    nats_close_flush_error, nats_connect_error, nats_flush_error, nats_publish_error,
};

/// NATS-backed message producer.
pub(crate) struct NatsProducer {
    config: Config,
    client: Mutex<Option<Client>>,
}

impl NatsProducer {
    /// Create a producer that connects lazily on first use.
    pub(crate) fn new(config: Config) -> AppResult<Self> {
        config.validate()?;
        Ok(Self {
            config,
            client: Mutex::new(None),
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

/// NATS headers for `headers`, or `None` when there are none.
pub(crate) fn to_headers(headers: &HashMap<String, String>) -> AppResult<Option<HeaderMap>> {
    if headers.is_empty() {
        return Ok(None);
    }
    let invalid = |name: &str| {
        AppError::new(
            ErrorCode::InvalidInput,
            format!("invalid NATS header {name:?}"),
        )
    };
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let header: HeaderName = name
            .parse()
            .map_err(|error| invalid(name).with_cause(error))?;
        let value: HeaderValue = value
            .parse()
            .map_err(|error| invalid(name).with_cause(error))?;
        map.insert(header, value);
    }
    Ok(Some(map))
}

#[async_trait]
impl MessageProducer<Vec<u8>> for NatsProducer {
    async fn send(&self, msg: Message<Vec<u8>>) -> AppResult<()> {
        validate_subject("NATS subject", &msg.topic)?;
        let subject = subject_for(&self.config, &msg.topic)?;
        let headers = to_headers(&msg.headers)?;
        let client = self.client().await?;
        let payload = Bytes::from(msg.payload);
        match headers {
            Some(headers) => client.publish_with_headers(subject, headers, payload).await,
            None => client.publish(subject, payload).await,
        }
        .map_err(nats_publish_error)?;
        debug!(topic = %msg.topic, "message sent to NATS");
        Ok(())
    }

    async fn send_batch(&self, msgs: Vec<Message<Vec<u8>>>) -> AppResult<()> {
        for msg in msgs {
            self.send(msg).await?;
        }
        Ok(())
    }

    async fn flush(&self, _timeout: Duration) -> AppResult<()> {
        let client = self.client().await?;
        client.flush().await.map_err(nats_flush_error)
    }

    async fn close(&self) -> AppResult<()> {
        let client = self.client.lock().await.take();
        if let Some(client) = client {
            client.flush().await.map_err(nats_close_flush_error)?;
        }
        Ok(())
    }
}

#[async_trait]
impl EventProducer for NatsProducer {
    async fn publish(&self, topic: &str, event: Event) -> AppResult<()> {
        self.send(Message::new(topic, event.to_json()?)).await
    }

    async fn publish_batch(&self, topic: &str, events: Vec<Event>) -> AppResult<()> {
        for event in events {
            self.publish(topic, event).await?;
        }
        Ok(())
    }
}
