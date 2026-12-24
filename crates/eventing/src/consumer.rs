//! Durable command consumption: captures and operation cancels.

use async_nats::jetstream::consumer::{Consumer, pull};
use futures_util::StreamExt as _;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::topology::{self, CommandDurable};
use crate::{ConsumeError, NatsPublisher, consume_cancel, consume_capture};

/// Outcome of one joined command-consumer run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConsumerReport {
    /// New commands applied.
    pub applied: usize,
    /// Inbox duplicates absorbed.
    pub duplicates: usize,
    /// Poison commands acknowledged.
    pub malformed: usize,
    /// Transient deliveries left for redelivery.
    pub failed: usize,
}

/// Consumes capture commands until cancellation and acknowledges only durable outcomes.
///
/// With `provision_topology` false the capture durable must already exist as Edge specified it; it
/// is fetched and verified, never created. With it true (an unauthenticated development broker
/// only) the stream and durable are created when absent.
///
/// # Errors
///
/// Returns [`crate::PublishError`] when the durable is absent or different (verified mode) or when
/// stream or durable setup fails (provisioning mode).
pub async fn run_command_consumer(
    publisher: &NatsPublisher,
    pool: &PgPool,
    durable_name: &str,
    provision_topology: bool,
    cancellation: CancellationToken,
) -> Result<ConsumerReport, crate::PublishError> {
    let durable = CommandDurable::capture(durable_name);
    let consumer = open(publisher, &durable, provision_topology).await?;
    run(consumer, pool, Command::Capture, cancellation).await
}

/// Consumes operation cancels until `cancellation`, in the same way as [`run_command_consumer`].
///
/// # Errors
///
/// Returns [`crate::PublishError`] when the durable is absent or different (verified mode) or when
/// stream or durable setup fails (provisioning mode).
pub async fn run_cancel_consumer(
    publisher: &NatsPublisher,
    pool: &PgPool,
    provision_topology: bool,
    cancellation: CancellationToken,
) -> Result<ConsumerReport, crate::PublishError> {
    let consumer = open(publisher, &CommandDurable::CANCEL, provision_topology).await?;
    run(consumer, pool, Command::Cancel, cancellation).await
}

/// What the messages of one durable ask for.
#[derive(Debug, Clone, Copy)]
enum Command {
    Capture,
    Cancel,
}

impl Command {
    const fn name(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Cancel => "cancel",
        }
    }

    const fn counter(self) -> &'static str {
        match self {
            Self::Capture => "ratatoskr_extractor_commands_total",
            Self::Cancel => "ratatoskr_extractor_cancels_total",
        }
    }

    fn count(self, outcome: &'static str) {
        metrics::counter!(self.counter(), "outcome" => outcome).increment(1);
    }

    async fn consume(
        self,
        pool: &PgPool,
        subject: &str,
        payload: &[u8],
    ) -> Result<crate::Reception, ConsumeError> {
        match self {
            Self::Capture => consume_capture(pool, subject, payload).await,
            Self::Cancel => consume_cancel(pool, subject, payload).await,
        }
    }
}

async fn open(
    publisher: &NatsPublisher,
    durable: &CommandDurable<'_>,
    provision_topology: bool,
) -> Result<Consumer<pull::Config>, crate::PublishError> {
    if !provision_topology {
        return topology::command_consumer(publisher.context(), durable)
            .await
            .map_err(crate::PublishError::new);
    }
    publisher.ensure_command_stream().await?;
    publisher
        .context()
        .get_stream(crate::COMMAND_STREAM)
        .await
        .map_err(crate::PublishError::new)?
        .get_or_create_consumer(durable.name, durable.config())
        .await
        .map_err(crate::PublishError::new)
}

async fn run(
    consumer: Consumer<pull::Config>,
    pool: &PgPool,
    command: Command,
    cancellation: CancellationToken,
) -> Result<ConsumerReport, crate::PublishError> {
    let mut messages = consumer
        .messages()
        .await
        .map_err(crate::PublishError::new)?;
    let mut report = ConsumerReport::default();
    loop {
        let message = tokio::select! {
            biased;
            () = cancellation.cancelled() => break,
            next = messages.next() => next,
        };
        let Some(message) = message else { break };
        let message = match message {
            Ok(message) => message,
            Err(error) => {
                report.failed += 1;
                tracing::warn!(command = command.name(), error = %error, "command delivery failed");
                continue;
            }
        };
        let subject = message.subject.to_string();
        match command.consume(pool, &subject, &message.payload).await {
            Ok(crate::Reception::Applied) => {
                report.applied += 1;
                command.count("applied");
            }
            Ok(crate::Reception::Duplicate) => {
                report.duplicates += 1;
                command.count("duplicate");
            }
            Err(error) if should_redeliver(&error) => {
                report.failed += 1;
                command.count("failed");
                tracing::warn!(command = command.name(), error = %error, "command persistence failed");
                continue;
            }
            Err(error) => {
                report.malformed += 1;
                command.count("rejected");
                tracing::warn!(command = command.name(), error = %error, "command was rejected");
            }
        }
        if let Err(error) = message.ack().await {
            report.failed += 1;
            tracing::warn!(command = command.name(), error = %error, "command acknowledgement failed");
        }
    }
    Ok(report)
}

const fn should_redeliver(error: &ConsumeError) -> bool {
    matches!(error, ConsumeError::Database(_))
}
