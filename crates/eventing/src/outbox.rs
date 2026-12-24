//! The outbox and the inbox of the `extractor` schema on `ratatoskr-service-runtime`.

use std::time::Duration;

use ratatoskr_service_runtime::{
    Inbox, NatsPublisher, Outbox, OutboxMessage, OutboxStats, Publisher, Relay, RelaySettings,
    SchemaName,
};
use sqlx::{PgConnection, PgPool};

/// How long a published message stays in the table, for an operator who looks for it.
///
/// A document fact can have 8 MB, so the 7 days of the default would keep a copy of a week of
/// documents. A shorter time is safe because every message has a random identity: what stops a
/// repeated command from publishing again is the inbox and the state of the run, not this row.
const KEEP_PUBLISHED: Duration = Duration::from_hours(24);

fn schema() -> Result<SchemaName, sqlx::Error> {
    SchemaName::parse("extractor").map_err(|error| sqlx::Error::Configuration(error.into()))
}

pub(crate) fn inbox() -> Result<Inbox, sqlx::Error> {
    Ok(Inbox::new(schema()?))
}

/// Queues `message` in the transaction of `connection`.
pub(crate) async fn enqueue(
    connection: &mut PgConnection,
    message: &OutboxMessage,
) -> Result<(), sqlx::Error> {
    Outbox::new(schema()?).enqueue(connection, message).await?;
    Ok(())
}

/// The relay that publishes the outbox over `client`.
///
/// # Errors
///
/// `sqlx::Error` when the schema name is refused, which the tests rule out.
pub fn relay(
    pool: &PgPool,
    client: &async_nats::Client,
    interval: Duration,
    batch: u32,
) -> Result<Relay<NatsPublisher>, sqlx::Error> {
    relay_with(pool, NatsPublisher::new(client.clone()), interval, batch)
}

/// The relay of [`relay`] with another publisher.
///
/// # Errors
///
/// `sqlx::Error` when the schema name is refused, which the tests rule out.
pub fn relay_with<P: Publisher>(
    pool: &PgPool,
    publisher: P,
    interval: Duration,
    batch: u32,
) -> Result<Relay<P>, sqlx::Error> {
    let settings = RelaySettings {
        poll: interval,
        batch,
        keep_published: Some(KEEP_PUBLISHED),
        ..RelaySettings::default()
    };
    Ok(Relay::new(
        pool.clone(),
        Outbox::new(schema()?),
        publisher,
        settings,
    ))
}

/// Counts the messages that wait and the messages that will never be published.
///
/// # Errors
///
/// `sqlx::Error` when the query fails.
pub async fn outbox_stats(pool: &PgPool) -> Result<OutboxStats, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    Outbox::new(schema()?).stats(&mut connection).await
}
