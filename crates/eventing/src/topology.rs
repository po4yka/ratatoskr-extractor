//! The Edge-provisioned durables the extractor depends on (XR-021 CONTRACTS.md S02 rule 6, S04).
//!
//! A production process fetches these by name and verifies them against their specification; it
//! never creates a stream, a consumer or a bucket. A development process against an
//! unauthenticated broker may provision them itself.

use std::time::Duration;

use async_nats::jetstream::Context;
use async_nats::jetstream::consumer::{AckPolicy, Consumer, DeliverPolicy, pull};

use crate::{COMMAND_STREAM, EVENTS_STREAM, NatsPublisher};

/// The inbox prefix of every extractor connection (XR-021 CONTRACTS.md R3-01). The identity's
/// stanza may subscribe to `_INBOX_extractor.>` and nothing else, so no other service can read the
/// replies this process receives.
pub(crate) const INBOX_PREFIX: &str = "_INBOX_extractor";
/// The only capture durable a production process may consume.
pub const CAPTURE_DURABLE: &str = "ratatoskr_extractor_capture";
/// The durable that brings the cancels of every operation of the fleet.
const CANCEL_DURABLE: &str = "ratatoskr_extractor_operation_cancels";
const COMMAND_ACK_WAIT: Duration = Duration::from_secs(30);

/// Specification of a durable on the command stream.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CommandDurable<'a> {
    pub name: &'a str,
    /// The only name a production process may consume.
    fixed_name: &'static str,
    filter: &'static str,
    max_deliver: i64,
}

impl<'a> CommandDurable<'a> {
    /// A cancel is redelivered until it is applied: a database that is down must not lose it.
    pub(crate) const CANCEL: CommandDurable<'static> = CommandDurable {
        name: CANCEL_DURABLE,
        fixed_name: CANCEL_DURABLE,
        filter: crate::CANCEL_SUBJECT,
        max_deliver: -1,
    };

    pub(crate) const fn capture(name: &'a str) -> Self {
        Self {
            name,
            fixed_name: CAPTURE_DURABLE,
            filter: crate::CAPTURE_SUBJECT,
            max_deliver: 12,
        }
    }

    /// Configuration used when a development process creates the durable itself.
    pub(crate) fn config(&self) -> pull::Config {
        pull::Config {
            durable_name: Some(self.name.to_owned()),
            filter_subject: self.filter.to_owned(),
            ack_policy: AckPolicy::Explicit,
            ack_wait: COMMAND_ACK_WAIT,
            max_deliver: self.max_deliver,
            ..pull::Config::default()
        }
    }
}

/// The durable the extractor reads render results from.
pub(crate) const RENDER_AWAITS_DURABLE: &str = "ratatoskr_extractor_render_awaits";
const RENDER_AWAITS_FILTER: &str = "evt.content.render.>";
const RENDER_AWAITS_ACK_WAIT: Duration = Duration::from_secs(30);

/// A durable the extractor depends on is absent, unreachable or differs from its specification.
#[derive(Debug, thiserror::Error)]
#[error(
    "the durable `{durable}` is missing, unreachable, not permitted or differs from its \
     specification; start ratatoskr-edge first so it provisions the topology"
)]
pub struct TopologyError {
    durable: String,
}

impl TopologyError {
    fn new(durable: &str) -> Self {
        Self {
            durable: durable.to_owned(),
        }
    }
}

/// Configuration used when a development process creates the render-await consumer itself.
pub(crate) fn render_awaits_config() -> pull::Config {
    pull::Config {
        durable_name: None,
        filter_subject: RENDER_AWAITS_FILTER.to_owned(),
        ack_policy: AckPolicy::None,
        inactive_threshold: Duration::from_mins(2),
        ..pull::Config::default()
    }
}

/// Fetches a command durable and verifies it against its specification.
pub(crate) async fn command_consumer(
    context: &Context,
    durable: &CommandDurable<'_>,
) -> Result<Consumer<pull::Config>, TopologyError> {
    let consumer = context
        .get_consumer_from_stream::<pull::Config, _, _>(durable.name, COMMAND_STREAM)
        .await
        .map_err(|_| TopologyError::new(durable.name))?;
    let config = &consumer.cached_info().config;
    let matches = config.durable_name.as_deref() == Some(durable.fixed_name)
        && config.filter_subject == durable.filter
        && config.ack_policy == AckPolicy::Explicit
        && config.ack_wait == COMMAND_ACK_WAIT
        && config.max_deliver == durable.max_deliver;
    if matches {
        Ok(consumer)
    } else {
        Err(TopologyError::new(durable.name))
    }
}

/// Fetches the render-await durable and verifies it against its specification.
pub(crate) async fn render_awaits_consumer(
    context: &Context,
) -> Result<Consumer<pull::Config>, TopologyError> {
    let consumer = context
        .get_consumer_from_stream::<pull::Config, _, _>(RENDER_AWAITS_DURABLE, EVENTS_STREAM)
        .await
        .map_err(|_| TopologyError::new(RENDER_AWAITS_DURABLE))?;
    let config = &consumer.cached_info().config;
    let matches = config.durable_name.as_deref() == Some(RENDER_AWAITS_DURABLE)
        && config.filter_subject == RENDER_AWAITS_FILTER
        && config.ack_policy == AckPolicy::None
        && config.deliver_policy == DeliverPolicy::New
        && config.ack_wait == RENDER_AWAITS_ACK_WAIT;
    if matches {
        Ok(consumer)
    } else {
        Err(TopologyError::new(RENDER_AWAITS_DURABLE))
    }
}

/// Checks that Edge provisioned every durable this process uses, without creating anything.
///
/// # Errors
///
/// Returns [`TopologyError`] naming the first durable that is absent, unreachable or different.
pub async fn verify_bus_topology(
    publisher: &NatsPublisher,
    durable_name: &str,
) -> Result<(), TopologyError> {
    command_consumer(publisher.context(), &CommandDurable::capture(durable_name)).await?;
    command_consumer(publisher.context(), &CommandDurable::CANCEL).await?;
    render_awaits_consumer(publisher.context()).await?;
    Ok(())
}
