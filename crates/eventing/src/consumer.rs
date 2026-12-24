//! Durable command consumption: captures and operation cancels.

use ratatoskr_service_runtime::{Disposition, Inbox, Incoming, Processor, Supervisor};
use sqlx::PgPool;

use crate::topology::{self, CommandDurable};
use crate::{BusConnection, ConsumeError, Reception, consume_cancel, consume_capture, outbox};

/// Starts the consumers of the two command durables in `tasks`.
///
/// They look their durables up and never create them. While a durable is absent or differs from its
/// specification, its component is down and the lookup is repeated.
///
/// # Errors
///
/// `sqlx::Error` when the schema name is refused, which the tests rule out.
pub fn spawn_consumers(
    tasks: &mut Supervisor,
    bus: &BusConnection,
    pool: &PgPool,
    capture_durable: &str,
) -> Result<(), sqlx::Error> {
    for (durable, processor) in [
        (
            CommandDurable::capture(capture_durable),
            CommandProcessor::captures(pool)?,
        ),
        (CommandDurable::CANCEL, CommandProcessor::cancels(pool)?),
    ] {
        tasks.spawn_consumer(bus.client().clone(), durable.spec(), processor);
    }
    Ok(())
}

/// Reports in `tasks` whether the durable of the render results is there, as Edge specified it.
///
/// A render reads that durable only while it waits for a result, so without this component a
/// missing durable would show only as failed renders.
pub fn spawn_render_awaits_check(tasks: &mut Supervisor, bus: &BusConnection) {
    let context = bus.context().clone();
    tasks.spawn(topology::RENDER_AWAITS_DURABLE, move |attempt| {
        let context = context.clone();
        async move {
            topology::render_awaits_consumer(&context).await?;
            attempt.component.ready();
            attempt.shutdown.cancelled().await;
            Ok(())
        }
    });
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
}

/// Applies the commands of one durable and counts what became of them.
#[derive(Debug)]
pub struct CommandProcessor {
    pool: PgPool,
    inbox: Inbox,
    command: Command,
}

impl CommandProcessor {
    /// Applies capture commands.
    ///
    /// # Errors
    ///
    /// `sqlx::Error` when the schema name is refused, which the tests rule out.
    pub fn captures(pool: &PgPool) -> Result<Self, sqlx::Error> {
        Self::new(pool, Command::Capture)
    }

    /// Applies cancels of operations.
    ///
    /// # Errors
    ///
    /// `sqlx::Error` when the schema name is refused, which the tests rule out.
    pub fn cancels(pool: &PgPool) -> Result<Self, sqlx::Error> {
        Self::new(pool, Command::Cancel)
    }

    fn new(pool: &PgPool, command: Command) -> Result<Self, sqlx::Error> {
        Ok(Self {
            pool: pool.clone(),
            inbox: outbox::inbox()?,
            command,
        })
    }
}

impl Processor for CommandProcessor {
    async fn process(&self, message: &Incoming) -> Disposition {
        let (subject, payload) = (message.subject.as_str(), message.payload.as_slice());
        let result = match self.command {
            Command::Capture => consume_capture(&self.pool, subject, payload).await,
            Command::Cancel => consume_cancel(&self.pool, subject, payload).await,
        };
        let (outcome, disposition) = match &result {
            Ok(Reception::Applied) => ("applied", Disposition::Done),
            Ok(Reception::Duplicate) => ("duplicate", Disposition::Done),
            Err(ConsumeError::Database(_)) => ("failed", Disposition::Retry),
            Err(_) => ("rejected", Disposition::Reject("invalid_command")),
        };
        metrics::counter!(self.command.counter(), "outcome" => outcome).increment(1);
        if let Err(error) = result {
            tracing::warn!(command = self.command.name(), outcome, %error, "a command was not applied");
        }
        self.inbox.clean_up(&self.pool).await;
        disposition
    }
}
