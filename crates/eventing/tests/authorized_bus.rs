//! The extractor under its narrow NATS identity against an authorization-enabled broker
//! (XR-021 CONTRACTS.md S03 and S04).
//!
//! An administrator provisions the topology the way Edge does; the extractor identity then
//! consumes, publishes and awaits renders with exactly the permissions of
//! `deploy/nats/identity.conf`. A denied publish is visible to the server log only, so every
//! refusal is observed through a missing acknowledgement or an error.

use std::path::PathBuf;
use std::time::Duration;

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, pull};
use async_nats::jetstream::{self, Context};
use extractor_eventing::{
    NatsPublisher, Publisher, RenderBus, RenderOutcome, request_render, run_cancel_consumer,
    run_command_consumer, run_outbox_once, verify_bus_topology,
};
use extractor_persistence::test_support::TestDatabase;
use extractor_test_support::broker::{AuthorizedBroker, TestIdentity};
use extractor_test_support::capture::{CaptureCommandJson, cancel_command};
use futures_util::StreamExt as _;
use ratatoskr_identifiers::{
    BlobOwner, BlobRef, ContentDigest, DigestAlgorithm, DigestHex, MediaType,
};
use render_job::{
    NetworkEvidence, RENDER_COMPLETED_SUBJECT, RENDER_REQUESTED_SUBJECT, RenderBudgets,
    RenderCommand, RenderCompleted,
};
use tokio_util::sync::CancellationToken;

// These names and settings must equal `platform_eventing::stream`; the workspace check pins the
// permission stanza that grants them.
const COMMANDS: &str = "ratatoskr_commands";
const EVENTS: &str = "ratatoskr_events";
const CAPTURE_DURABLE: &str = "ratatoskr_extractor_capture";
const CAPTURE_SUBJECT: &str = "cmd.content.capture.requested.v1";
const CANCEL_DURABLE: &str = "ratatoskr_extractor_operation_cancels";
const CANCEL_SUBJECT: &str = "cmd.platform.operation.cancel_requested.v1";
const RENDER_AWAITS_DURABLE: &str = "ratatoskr_extractor_render_awaits";
const FOREIGN_DURABLE: &str = "ratatoskr_x_browser_capture";

struct Harness {
    broker: AuthorizedBroker,
    admin: Context,
    seed: PathBuf,
}

impl Harness {
    /// Starts the broker with the shipped fragment and, when `durables` is set, provisions both
    /// streams and the fixed durables as an administrator.
    async fn start(durables: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let fragment = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/nats/identity.conf"
        ))?;
        Self::start_with_fragment(durables, &fragment).await
    }

    /// Starts the broker with `fragment` as the extractor's stanza.
    async fn start_with_fragment(
        durables: bool,
        fragment: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let identity = TestIdentity::generate()?;
        let broker = AuthorizedBroker::start(&identity.substitute_into(fragment)?).await?;
        let seed = identity.write_seed(broker.directory(), "extractor")?;
        let administrator = NatsPublisher::connect_with_options(
            broker.url(),
            async_nats::ConnectOptions::with_user_and_password(
                AuthorizedBroker::ADMIN_USER.to_owned(),
                broker.admin_password().to_owned(),
            ),
        )
        .await?;
        administrator.ensure_command_stream().await?;
        administrator.ensure_event_stream().await?;
        let admin = administrator.context().clone();
        if durables {
            create_capture_durable(&admin, Duration::from_secs(30)).await?;
            create_cancel_durable(&admin, -1).await?;
            admin
                .create_consumer_on_stream(
                    pull::Config {
                        durable_name: Some(RENDER_AWAITS_DURABLE.to_owned()),
                        filter_subject: "evt.content.render.>".to_owned(),
                        ack_policy: AckPolicy::None,
                        deliver_policy: DeliverPolicy::New,
                        ack_wait: Duration::from_secs(30),
                        ..pull::Config::default()
                    },
                    EVENTS,
                )
                .await?;
            admin
                .create_consumer_on_stream(
                    pull::Config {
                        durable_name: Some(FOREIGN_DURABLE.to_owned()),
                        filter_subject: "cmd.x.capture.requested.v1".to_owned(),
                        ack_policy: AckPolicy::Explicit,
                        ..pull::Config::default()
                    },
                    COMMANDS,
                )
                .await?;
        }
        Ok(Self {
            broker,
            admin,
            seed,
        })
    }

    async fn admin_client(&self) -> Result<async_nats::Client, Box<dyn std::error::Error>> {
        Ok(async_nats::ConnectOptions::with_user_and_password(
            AuthorizedBroker::ADMIN_USER.to_owned(),
            self.broker.admin_password().to_owned(),
        )
        .connect(self.broker.url())
        .await?)
    }

    async fn extractor(&self) -> Result<NatsPublisher, Box<dyn std::error::Error>> {
        Ok(NatsPublisher::connect_with_nkey(self.broker.url(), &self.seed).await?)
    }
}

async fn create_capture_durable(
    admin: &Context,
    ack_wait: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    admin
        .create_consumer_on_stream(
            pull::Config {
                durable_name: Some(CAPTURE_DURABLE.to_owned()),
                filter_subject: CAPTURE_SUBJECT.to_owned(),
                ack_policy: AckPolicy::Explicit,
                ack_wait,
                max_deliver: 12,
                ..pull::Config::default()
            },
            COMMANDS,
        )
        .await?;
    Ok(())
}

async fn create_cancel_durable(
    admin: &Context,
    max_deliver: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    admin
        .create_consumer_on_stream(
            pull::Config {
                durable_name: Some(CANCEL_DURABLE.to_owned()),
                filter_subject: CANCEL_SUBJECT.to_owned(),
                ack_policy: AckPolicy::Explicit,
                ack_wait: Duration::from_secs(30),
                max_deliver,
                ..pull::Config::default()
            },
            COMMANDS,
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn the_extractor_identity_reads_and_acknowledges_cancels()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::start(true).await?;
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let valid = cancel_command(
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
        "ratatoskr-platform",
    );
    // A command that can never be applied must not be delivered for ever.
    for payload in [b"{}".to_vec(), valid] {
        harness
            .admin
            .publish(CANCEL_SUBJECT, payload.into())
            .await?
            .await?;
    }

    let publisher = harness.extractor().await?;
    verify_bus_topology(&publisher, CAPTURE_DURABLE).await?;
    let cancellation = CancellationToken::new();
    let consumer = tokio::spawn({
        let (publisher, pool) = (publisher.clone(), pool.clone());
        let cancellation = cancellation.clone();
        async move { run_cancel_consumer(&publisher, &pool, false, cancellation).await }
    });
    wait_for(|| async {
        sqlx::query_scalar::<_, i64>("select count(*) from extractor.operation_cancels")
            .fetch_one(pool)
            .await
            .is_ok_and(|recorded| recorded == 1)
    })
    .await?;
    cancellation.cancel();
    let report = consumer.await??;
    assert_eq!((report.applied, report.malformed), (1, 1));
    let mut durable = harness
        .admin
        .get_consumer_from_stream::<pull::Config, _, _>(CANCEL_DURABLE, COMMANDS)
        .await?;
    assert_eq!(durable.info().await?.num_ack_pending, 0);
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn a_cancel_durable_that_gives_up_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::start(true).await?;
    harness
        .admin
        .delete_consumer_from_stream(CANCEL_DURABLE, COMMANDS)
        .await?;
    create_cancel_durable(&harness.admin, 12).await?;
    let publisher = harness.extractor().await?;
    let message = verify_bus_topology(&publisher, CAPTURE_DURABLE)
        .await
        .err()
        .ok_or("a different durable must fail verification")?
        .to_string();
    assert!(message.contains(CANCEL_DURABLE), "{message}");
    Ok(())
}

#[tokio::test]
async fn the_extractor_identity_consumes_and_publishes_without_creating_topology()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::start(true).await?;
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let capture = CaptureCommandJson::url("https://example.test/article");
    harness
        .admin
        .publish(CAPTURE_SUBJECT, capture.to_bytes().into())
        .await?
        .await?;

    let publisher = harness.extractor().await?;
    let cancellation = CancellationToken::new();
    let consumer = tokio::spawn({
        let publisher = publisher.clone();
        let pool = pool.clone();
        let cancellation = cancellation.clone();
        async move {
            run_command_consumer(&publisher, &pool, CAPTURE_DURABLE, false, cancellation).await
        }
    });
    wait_for(|| async {
        let applied: i64 = sqlx::query_scalar("select count(*) from extractor.inbox_events")
            .fetch_one(pool)
            .await
            .unwrap_or(0);
        applied == 1
    })
    .await?;
    cancellation.cancel();
    let report = consumer.await??;
    assert_eq!(report.applied, 1);

    // The queued report is the outbox row the capture itself produced; the document fact is the
    // other subject this identity may publish.
    let command_id: uuid::Uuid =
        sqlx::query_scalar("select command_id from extractor.inbox_events")
            .fetch_one(pool)
            .await?;
    sqlx::query(
        "insert into extractor.outbox_events
             (outbox_id, message_id, causation_command_id, operation_id, subject, payload,
              enqueued_at, next_attempt_at)
         values ($1, $2, $3, $4, 'evt.content.document.extracted.v1', '{\"probe\": true}'::jsonb,
                 now(), now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(uuid::Uuid::now_v7())
    .bind(command_id)
    .bind(capture.operation_id)
    .execute(pool)
    .await?;
    let outbox = run_outbox_once(pool, &publisher, "authorized-bus-test", 10).await?;
    assert_eq!((outbox.claimed, outbox.published, outbox.failed), (2, 2, 0));

    let mut events = harness.admin.get_stream(EVENTS).await?;
    assert_eq!(events.info().await?.state.messages, 2);
    // Acknowledgements travelled through the narrow `$JS.ACK` grant: nothing stays pending.
    let mut durable = harness
        .admin
        .get_consumer_from_stream::<pull::Config, _, _>(CAPTURE_DURABLE, COMMANDS)
        .await?;
    let info = durable.info().await?;
    assert_eq!(
        (info.num_ack_pending, info.ack_floor.stream_sequence),
        (0, 1)
    );
    database.cleanup().await?;
    Ok(())
}

/// The stanza with its subscribe grant replaced by exactly `grant`.
fn subscribing_only_to(fragment: &str, grant: &str) -> String {
    fragment
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("subscribe:") {
                format!("        subscribe: {{ allow: [\"{grant}\"] }}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn the_publisher_completes_jetstream_requests_under_its_own_inbox_prefix()
-> Result<(), Box<dyn std::error::Error>> {
    // XR-021 CONTRACTS.md R3-01: the identity may subscribe to its own prefix and to nothing else,
    // so every reply to a JetStream request must arrive on that prefix.
    let fragment = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/nats/identity.conf"
    ))?;
    let narrowed = subscribing_only_to(&fragment, "_INBOX_extractor.>");
    assert!(narrowed.contains("_INBOX_extractor.>"));
    let harness = Harness::start_with_fragment(true, &narrowed).await?;
    let capture = CaptureCommandJson::url("https://example.test/article");
    harness
        .admin
        .publish(CAPTURE_SUBJECT, capture.to_bytes().into())
        .await?
        .await?;

    let publisher = harness.extractor().await?;
    let consumer = publisher
        .context()
        .get_consumer_from_stream::<pull::Config, _, _>(CAPTURE_DURABLE, COMMANDS)
        .await?;
    let mut batch = consumer
        .fetch()
        .max_messages(1)
        .expires(Duration::from_secs(5))
        .messages()
        .await?;
    let delivery = tokio::time::timeout(Duration::from_secs(10), batch.next())
        .await?
        .ok_or("the capture durable delivered nothing")?
        .map_err(|error| error.to_string())?;
    assert_eq!(delivery.subject.as_str(), CAPTURE_SUBJECT);
    delivery
        .double_ack()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_render_request_is_awaited_through_the_fixed_durable()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::start(true).await?;
    let publisher = harness.extractor().await?;
    let render_id = uuid::Uuid::now_v7();

    // The stub plays the browser worker: it answers the one request with a completion.
    let admin_client = harness.admin_client().await?;
    let mut requests = admin_client.subscribe(RENDER_REQUESTED_SUBJECT).await?;
    // The broker must register the subscription before the extractor connection publishes, or it
    // routes the request to nobody. `flush` only drains this client's write buffer. The broker
    // handles the operations of one connection in order, so an answered request proves that it
    // has handled the subscription.
    jetstream::new(admin_client.clone()).query_account().await?;
    let admin = harness.admin.clone();
    let stub = tokio::spawn(async move {
        let Some(message) = requests.next().await else {
            return Err("the render request never arrived".to_owned());
        };
        let command: RenderCommand =
            serde_json::from_slice(&message.payload).map_err(|error| error.to_string())?;
        complete_render(&admin, &command)
            .await
            .map_err(|error| error.to_string())
    });

    let command = render_command(render_id);
    let bus = RenderBus::new(publisher.context().clone(), false);
    let outcome = request_render(&bus, &command).await?;
    stub.await??;

    let RenderOutcome::Completed(completed) = outcome else {
        return Err("the stub answered with a completion".into());
    };
    assert_eq!(completed.render_id, render_id);
    Ok(())
}

#[tokio::test]
async fn one_process_has_one_render_in_flight() -> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::start(true).await?;
    let publisher = harness.extractor().await?;
    let admin_client = async_nats::ConnectOptions::with_user_and_password(
        AuthorizedBroker::ADMIN_USER.to_owned(),
        harness.broker.admin_password().to_owned(),
    )
    .connect(harness.broker.url())
    .await?;
    let mut requests = admin_client.subscribe(RENDER_REQUESTED_SUBJECT).await?;
    jetstream::new(admin_client.clone()).query_account().await?;

    // Clones of one bus are what the parallel runs of one process hold.
    let bus = RenderBus::new(publisher.context().clone(), false);
    let runs = [uuid::Uuid::now_v7(), uuid::Uuid::now_v7()].map(|render_id| {
        let bus = bus.clone();
        tokio::spawn(async move { request_render(&bus, &render_command(render_id)).await })
    });

    let first = requests.next().await.ok_or("no render request arrived")?;
    let early = tokio::time::timeout(Duration::from_millis(500), requests.next()).await;
    assert!(
        early.is_err(),
        "the second request must wait: either run could consume the answer of the other"
    );
    complete_render(&harness.admin, &serde_json::from_slice(&first.payload)?).await?;
    let second = tokio::time::timeout(Duration::from_secs(10), requests.next())
        .await?
        .ok_or("the second render request never arrived")?;
    complete_render(&harness.admin, &serde_json::from_slice(&second.payload)?).await?;

    for run in runs {
        assert!(matches!(run.await??, RenderOutcome::Completed(_)));
    }
    Ok(())
}

/// A cancelled run stops waiting, but the browser still renders its page.
#[tokio::test]
async fn an_abandoned_render_keeps_the_slot_until_its_answer()
-> Result<(), Box<dyn std::error::Error>> {
    let harness = Harness::start(true).await?;
    let publisher = harness.extractor().await?;
    let admin_client = harness.admin_client().await?;
    let mut requests = admin_client.subscribe(RENDER_REQUESTED_SUBJECT).await?;
    jetstream::new(admin_client.clone()).query_account().await?;
    let bus = RenderBus::new(publisher.context().clone(), false);
    let request = || {
        let bus = bus.clone();
        let command = render_command(uuid::Uuid::now_v7());
        tokio::spawn(async move { request_render(&bus, &command).await })
    };

    let abandoned = request();
    let first = requests.next().await.ok_or("no render request arrived")?;
    abandoned.abort();
    assert!(abandoned.await.is_err());
    let next = request();
    let early = tokio::time::timeout(Duration::from_millis(500), requests.next()).await;
    assert!(early.is_err(), "the browser is still busy with the first");

    complete_render(&harness.admin, &serde_json::from_slice(&first.payload)?).await?;
    let second = tokio::time::timeout(Duration::from_secs(10), requests.next())
        .await?
        .ok_or("the second render request never arrived")?;
    complete_render(&harness.admin, &serde_json::from_slice(&second.payload)?).await?;
    assert!(matches!(next.await??, RenderOutcome::Completed(_)));
    Ok(())
}

fn render_command(render_id: uuid::Uuid) -> RenderCommand {
    RenderCommand {
        render_id,
        operation_id: uuid::Uuid::now_v7(),
        correlation_id: "operation:authorized-bus".to_owned(),
        tenant_user_id: uuid::Uuid::now_v7(),
        url: "https://example.test/app".to_owned(),
        budgets: RenderBudgets {
            navigation_timeout_ms: 2_000,
            total_timeout_ms: 15_000,
            max_dom_bytes: 4_096,
        },
    }
}

/// Publishes the completion that the browser worker would send for `command`.
async fn complete_render(
    admin: &jetstream::Context,
    command: &RenderCommand,
) -> Result<(), Box<dyn std::error::Error>> {
    let completed = RenderCompleted {
        render_id: command.render_id,
        final_url: command.url.clone(),
        dom: BlobRef {
            owner_service: BlobOwner::parse("ratatoskr-browser-worker")?,
            digest: ContentDigest {
                algorithm: DigestAlgorithm::Sha256,
                hex: DigestHex::parse(&"a".repeat(64))?,
            },
            media_type: MediaType::parse("text/html")?,
            length_bytes: 10,
        },
        evidence: NetworkEvidence {
            hops: Vec::new(),
            blocked_requests: 0,
        },
    };
    admin
        .publish(
            RENDER_COMPLETED_SUBJECT,
            serde_json::to_vec(&completed)?.into(),
        )
        .await?
        .await?;
    Ok(())
}

#[tokio::test]
async fn the_broker_refuses_everything_outside_the_stanza() -> Result<(), Box<dyn std::error::Error>>
{
    let harness = Harness::start(true).await?;
    let publisher = harness.extractor().await?;

    // Another producer's fact is refused: a denied publish never receives an acknowledgement.
    let foreign = publisher
        .publish("evt.social.source.captured.v1", b"{}", "refused-1")
        .await;
    assert!(
        foreign.is_err(),
        "evt.social.source.captured.v1 must be refused"
    );

    // Another service's durable is invisible to this identity, while the administrator sees it.
    assert!(
        harness
            .admin
            .get_consumer_from_stream::<pull::Config, _, _>(FOREIGN_DURABLE, COMMANDS)
            .await
            .is_ok()
    );
    assert!(
        publisher
            .context()
            .get_consumer_from_stream::<pull::Config, _, _>(FOREIGN_DURABLE, COMMANDS)
            .await
            .is_err(),
        "CONSUMER.INFO on {FOREIGN_DURABLE} must be refused"
    );

    // Topology creation is refused: no stream, no consumer, no stream lookup.
    assert!(
        publisher
            .context()
            .create_stream(jetstream::stream::Config {
                name: "extractor_private".to_owned(),
                subjects: vec!["evt.extractor.private.>".to_owned()],
                ..jetstream::stream::Config::default()
            })
            .await
            .is_err()
    );
    assert!(
        publisher
            .context()
            .create_consumer_on_stream(
                pull::Config {
                    durable_name: Some("extractor_private".to_owned()),
                    ..pull::Config::default()
                },
                COMMANDS,
            )
            .await
            .is_err()
    );
    assert!(publisher.context().get_stream(COMMANDS).await.is_err());
    Ok(())
}

#[tokio::test]
async fn a_missing_or_different_durable_is_reported_and_never_created()
-> Result<(), Box<dyn std::error::Error>> {
    // Streams exist, the durables do not: Edge has not started yet.
    let harness = Harness::start(false).await?;
    let publisher = harness.extractor().await?;
    let database = TestDatabase::create().await?;

    let verification = verify_bus_topology(&publisher, CAPTURE_DURABLE).await;
    let message = verification
        .err()
        .ok_or("a missing durable must fail verification")?
        .to_string();
    assert!(message.contains(CAPTURE_DURABLE), "{message}");
    assert!(message.contains("ratatoskr-edge"), "{message}");
    let consumed = run_command_consumer(
        &publisher,
        database.database.pool(),
        CAPTURE_DURABLE,
        false,
        CancellationToken::new(),
    )
    .await;
    assert!(
        consumed.is_err(),
        "a missing durable must stop the consumer"
    );
    assert!(
        harness
            .admin
            .get_consumer_from_stream::<pull::Config, _, _>(CAPTURE_DURABLE, COMMANDS)
            .await
            .is_err(),
        "the extractor must not have created the durable"
    );

    // A durable that differs from the specification (ack wait) is refused as well.
    create_capture_durable(&harness.admin, Duration::from_mins(2)).await?;
    let consumed = run_command_consumer(
        &publisher,
        database.database.pool(),
        CAPTURE_DURABLE,
        false,
        CancellationToken::new(),
    )
    .await;
    assert!(
        consumed.is_err(),
        "a mismatched durable must stop the consumer"
    );
    database.cleanup().await?;
    Ok(())
}

async fn wait_for<F, Fut>(mut condition: F) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if condition().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("the condition did not hold within 20 seconds".into())
}
