//! The connection of this service to the bus, and the topology that a development process creates.

use std::time::Duration;

use async_nats::jetstream;
use async_nats::jetstream::stream::DiscardPolicy;

use crate::topology::{CommandDurable, INBOX_PREFIX};
use crate::{COMMAND_STREAM, EVENTS_STREAM};

/// How long one attempt to connect may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The bus cannot be reached, or it refuses the identity or the topology.
#[derive(Debug, thiserror::Error)]
#[error("the bus cannot be used")]
pub struct BusError(#[source] Box<dyn std::error::Error + Send + Sync>);

impl BusError {
    fn new(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self(Box::new(error))
    }
}

/// One connection to the bus with its `JetStream` context.
#[derive(Debug, Clone)]
pub struct BusConnection {
    client: async_nats::Client,
    context: jetstream::Context,
}

impl BusConnection {
    /// Connects to the configured NATS endpoint.
    ///
    /// # Errors
    ///
    /// Returns [`BusError`] when NATS is unavailable.
    pub async fn connect(url: &str) -> Result<Self, BusError> {
        Self::connect_with_options(url, async_nats::ConnectOptions::new()).await
    }

    /// Connects with the nkey seed stored in a deployment file.
    ///
    /// # Errors
    ///
    /// Returns [`BusError`] when the file, credentials, or NATS endpoint are unavailable.
    pub async fn connect_with_nkey(
        url: &str,
        seed_path: &std::path::Path,
    ) -> Result<Self, BusError> {
        let seed = tokio::fs::read_to_string(seed_path)
            .await
            .map_err(BusError::new)?;
        Self::connect_with_options(
            url,
            async_nats::ConnectOptions::with_nkey(seed.trim().to_owned()),
        )
        .await
    }

    /// Connects with caller-supplied authentication, for example an administrator that provisions
    /// topology the way Edge does. The connection always replies on the extractor's own inbox
    /// prefix, so no caller can build a connection the narrow stanza would starve.
    ///
    /// # Errors
    ///
    /// Returns [`BusError`] when NATS is unavailable or refuses the credentials.
    pub async fn connect_with_options(
        url: &str,
        options: async_nats::ConnectOptions,
    ) -> Result<Self, BusError> {
        let client = options
            .custom_inbox_prefix(INBOX_PREFIX)
            .connection_timeout(CONNECT_TIMEOUT)
            .connect(url)
            .await
            .map_err(BusError::new)?;
        Ok(Self::new(client))
    }

    /// Wraps a connection that one of the functions above opened.
    #[must_use]
    pub fn new(client: async_nats::Client) -> Self {
        Self {
            context: jetstream::new(client.clone()),
            client,
        }
    }

    /// The connection itself, for the relay and the consumers.
    #[must_use]
    pub const fn client(&self) -> &async_nats::Client {
        &self.client
    }

    /// The `JetStream` context of this connection.
    #[must_use]
    pub const fn context(&self) -> &jetstream::Context {
        &self.context
    }

    /// Creates the streams and the command durables that Edge creates on a deployed broker. Only a
    /// development process against an unauthenticated broker calls it.
    ///
    /// # Errors
    ///
    /// Returns [`BusError`] when the broker refuses stream or consumer management.
    pub async fn provision_topology(&self, capture_durable: &str) -> Result<(), BusError> {
        self.ensure_event_stream().await?;
        self.ensure_command_stream().await?;
        let commands = self
            .context
            .get_stream(COMMAND_STREAM)
            .await
            .map_err(BusError::new)?;
        for durable in [
            CommandDurable::capture(capture_durable),
            CommandDurable::CANCEL,
        ] {
            commands
                .get_or_create_consumer(durable.name, durable.config())
                .await
                .map_err(BusError::new)?;
        }
        Ok(())
    }

    /// Creates the bounded shared event stream when absent.
    ///
    /// # Errors
    ///
    /// Returns [`BusError`] when the broker refuses stream management.
    pub async fn ensure_event_stream(&self) -> Result<(), BusError> {
        self.ensure_stream(EVENTS_STREAM, "evt.>", DiscardPolicy::Old)
            .await
    }

    /// Creates the bounded shared command stream when absent.
    ///
    /// # Errors
    ///
    /// Returns [`BusError`] when the broker refuses stream management.
    pub async fn ensure_command_stream(&self) -> Result<(), BusError> {
        self.ensure_stream(COMMAND_STREAM, "cmd.>", DiscardPolicy::New)
            .await
    }

    async fn ensure_stream(
        &self,
        name: &str,
        subject: &str,
        discard: DiscardPolicy,
    ) -> Result<(), BusError> {
        self.context
            .get_or_create_stream(jetstream::stream::Config {
                name: name.to_owned(),
                subjects: vec![subject.to_owned()],
                retention: jetstream::stream::RetentionPolicy::Limits,
                storage: jetstream::stream::StorageType::File,
                discard,
                max_messages: 1_000_000,
                max_bytes: 1024 * 1024 * 1024,
                max_age: Duration::from_hours(168),
                duplicate_window: Duration::from_mins(2),
                num_replicas: 1,
                ..jetstream::stream::Config::default()
            })
            .await
            .map_err(BusError::new)?;
        Ok(())
    }
}
