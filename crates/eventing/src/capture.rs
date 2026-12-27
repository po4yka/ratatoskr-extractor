//! Typed capture-command intake: decode, inbox claim, source and run persistence.

use extractor_url_routing::{RoutingPolicy, SourceRoute, classify, normalize};
use ratatoskr_document_contracts::ContentCaptureRequested;
use ratatoskr_event_envelope::{
    CommandEnvelope, EnvelopeSchemaVersion, EventEnvelope, EventPayload as _, ProducerName,
};
use ratatoskr_identifiers::{
    BlobOwner, BlobRef, ContentDigest, DigestAlgorithm, DigestHex, EntityRef, EventId, Extensions,
    MediaType, OperationId, TenantRef, UserId, WireTimestamp,
};
use ratatoskr_operation_contracts::{OperationReported, OperationStatus};
use ratatoskr_service_runtime::OutboxMessage;
use sqlx::{PgPool, PgTransaction};

use crate::{
    CAPTURE_COMMAND_TYPE, CAPTURE_SUBJECT, ConsumeError, PRODUCER, QueuedRun, Reception, cancel,
    outbox,
};

/// Deployables allowed to request captures (XR-021 CONTRACTS.md S01).
const ALLOWED_PRODUCERS: [&str; 2] = ["ratatoskr-platform", "ratatoskr-x"];

/// Name under which the inbox records captures, whatever the durable of a development broker is.
const INBOX_CONSUMER: &str = crate::CAPTURE_DURABLE;

/// What a capture command asks the extractor to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureSource {
    /// An untrusted public address, syntactically parsed only.
    Url(url::Url),
    /// Bytes another service stored, named by a content-addressed reference.
    Blob(BlobRef),
}

/// Validated request to capture one public address or one stored blob.
#[derive(Debug, Clone)]
pub struct CaptureCommand {
    /// At-least-once deduplication key.
    pub command_id: uuid::Uuid,
    /// Platform operation whose work is requested.
    pub operation_id: OperationId,
    /// Deployable that issued the command.
    pub producer: ProducerName,
    /// Owner of the requested content.
    pub tenant_id: TenantRef,
    /// Cross-process correlation reference.
    pub correlation_id: EntityRef,
    /// Lowercase hexadecimal SHA-256 of the caller's idempotency string.
    pub idempotency_key: String,
    /// When the producer issued the command.
    pub requested_at: WireTimestamp,
    /// What to read.
    pub source: CaptureSource,
}

/// Decodes the typed `content.capture.requested.v1` command envelope.
///
/// Unknown additive members are ignored. URL destination policy remains the safe fetcher's
/// responsibility.
///
/// # Errors
///
/// Returns [`ConsumeError`] when the subject, command type, tenant, aggregate or typed payload is
/// invalid.
pub fn decode_capture(subject: &str, payload: &[u8]) -> Result<CaptureCommand, ConsumeError> {
    if subject != CAPTURE_SUBJECT {
        return Err(ConsumeError::InvalidSubject);
    }
    let envelope = CommandEnvelope::from_json(payload)?;
    if envelope.command_type.to_wire() != CAPTURE_COMMAND_TYPE {
        return Err(ConsumeError::InvalidCommandType);
    }
    if !ALLOWED_PRODUCERS.contains(&envelope.producer.as_str()) {
        return Err(ConsumeError::ForeignProducer);
    }
    let tenant_id = envelope.tenant_id.ok_or(ConsumeError::MissingTenant)?;
    let request = envelope.payload_as::<ContentCaptureRequested>()?;
    if envelope.aggregate_id != request.operation_id.as_entity_ref() {
        return Err(ConsumeError::AggregateMismatch);
    }
    let source = match (request.url, request.blob) {
        (Some(address), None) => {
            let url =
                url::Url::parse(address.as_str()).map_err(|_| ConsumeError::InvalidUrlScheme)?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(ConsumeError::InvalidUrlScheme);
            }
            CaptureSource::Url(url)
        }
        (None, Some(blob)) => {
            if !matches!(
                blob.digest.algorithm,
                ratatoskr_identifiers::DigestAlgorithm::Sha256
            ) {
                return Err(ConsumeError::InvalidArtifact);
            }
            CaptureSource::Blob(blob)
        }
        _ => return Err(ConsumeError::InvalidPayload),
    };
    Ok(CaptureCommand {
        command_id: envelope.command_id.0,
        operation_id: request.operation_id,
        tenant_id,
        producer: envelope.producer,
        correlation_id: envelope.correlation_id,
        idempotency_key: request.idempotency_key.hex.as_str().to_owned(),
        requested_at: envelope.issued_at,
        source,
    })
}

/// Consumes one capture command delivery.
///
/// The inbox row, the queued run and the operation report commit in one `PostgreSQL` transaction. A
/// repeated `command_id` performs no second effect: the inbox keeps it for 8 days and the run for
/// ever.
///
/// # Errors
///
/// Returns [`ConsumeError`] when the subject, command, contract values, or transaction are invalid.
pub async fn consume_capture(
    pool: &PgPool,
    subject: &str,
    payload: &[u8],
) -> Result<Reception, ConsumeError> {
    let command = decode_capture(subject, payload)?;

    let mut transaction = pool.begin().await?;
    let new = outbox::inbox()?
        .record(
            &mut transaction,
            INBOX_CONSUMER,
            command.command_id,
            subject,
        )
        .await?
        && queue_run(&mut transaction, &command).await?;
    if !new {
        transaction.commit().await?;
        return Ok(Reception::Duplicate);
    }

    let cancelled = cancel::end_queued_runs(
        &mut transaction,
        command.operation_id,
        command.tenant_id.user_id(),
    )
    .await?;
    if !cancelled {
        enqueue_queued_report(&mut transaction, &command).await?;
    }

    transaction.commit().await?;
    Ok(Reception::Applied)
}

/// Leases one queued run for bounded worker execution. The run carries `max_event_bytes`, the
/// policy of the process that claimed it, so its completion enforces the same limit.
///
/// # Errors
///
/// Returns [`ConsumeError`] when `PostgreSQL` cannot claim work.
pub async fn claim_queued_run(
    pool: &PgPool,
    claimed_by: &str,
    lease_seconds: i32,
    max_event_bytes: usize,
) -> Result<Option<QueuedRun>, ConsumeError> {
    let claimed = sqlx::query_as::<_, ClaimedRow>(
        "with next as (
             select r.run_id, r.owner_id, s.normalized_url, s.classification,
                    r.blob_owner, s.blob_digest_hex, r.blob_media_type, r.blob_length_bytes
               from extractor.extraction_runs r
               join extractor.sources s on s.source_id = r.source_id
              where r.status = 'queued'
                 or (r.status = 'running'
                     and (r.claimed_until is null or r.claimed_until <= clock_timestamp()))
              order by r.queued_at
              limit 1 for update of r skip locked
         )
         update extractor.extraction_runs r
            set status = 'running', started_at = coalesce(r.started_at, clock_timestamp()),
                claimed_by = $1,
                claimed_until = clock_timestamp() + make_interval(secs => $2)
           from next where r.run_id = next.run_id
          returning r.run_id, next.owner_id, next.normalized_url, next.classification,
                    next.blob_owner, next.blob_digest_hex, next.blob_media_type,
                    next.blob_length_bytes",
    )
    .bind(claimed_by)
    .bind(lease_seconds.clamp(1, 3_600))
    .fetch_optional(pool)
    .await?;
    claimed
        .map(|row| queued_run(row, max_event_bytes))
        .transpose()
}

/// Extends the lease of a run that is still in progress. Returns `false` when `claimed_by` no
/// longer holds it, for example because the run has ended.
///
/// # Errors
///
/// Returns [`ConsumeError`] when `PostgreSQL` cannot extend the lease.
pub async fn renew_lease(
    pool: &PgPool,
    run_id: uuid::Uuid,
    claimed_by: &str,
    lease_seconds: i32,
) -> Result<bool, ConsumeError> {
    let renewed = sqlx::query(
        "update extractor.extraction_runs
            set claimed_until = clock_timestamp() + make_interval(secs => $3)
          where run_id = $1 and status = 'running' and claimed_by = $2",
    )
    .bind(run_id)
    .bind(claimed_by)
    .bind(lease_seconds.clamp(1, 3_600))
    .execute(pool)
    .await?;
    Ok(renewed.rows_affected() == 1)
}

/// One claimed row: run, owner, source address, classification and the optional blob columns.
type ClaimedRow = (
    uuid::Uuid,
    uuid::Uuid,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

fn queued_run(row: ClaimedRow, max_event_bytes: usize) -> Result<QueuedRun, ConsumeError> {
    let (run_id, owner_id, url, classification, blob_owner, digest, media_type, length) = row;
    let blob = match (blob_owner, digest, media_type, length) {
        (Some(blob_owner), Some(digest), Some(media_type), Some(length)) => Some(BlobRef {
            owner_service: BlobOwner::parse(&blob_owner)
                .map_err(|_| ConsumeError::InvalidArtifact)?,
            digest: ContentDigest {
                algorithm: DigestAlgorithm::Sha256,
                hex: DigestHex::parse(&digest).map_err(|_| ConsumeError::InvalidArtifact)?,
            },
            media_type: MediaType::parse(&media_type).map_err(|_| ConsumeError::InvalidArtifact)?,
            length_bytes: u64::try_from(length).map_err(|_| ConsumeError::InvalidArtifact)?,
        }),
        _ => None,
    };
    Ok(QueuedRun {
        run_id,
        owner: UserId(owner_id),
        url,
        classification,
        blob,
        max_event_bytes,
    })
}

/// What a blob command claims about its bytes, stored on the run it queues and verified against
/// the peer store when the run is claimed (XR-021 CONTRACTS.md R3-14 rule 1).
struct BlobClaim {
    owner: String,
    media_type: String,
    length_bytes: i64,
}

/// The source row a run reads, the claim of its command and the pipeline generations recorded with
/// it.
struct IntakeSource {
    source_id: uuid::Uuid,
    claim: Option<BlobClaim>,
    policy_version: &'static str,
    normalizer_version: &'static str,
    parser_version: &'static str,
}

/// Queues the run of `command`. Returns `false` when the command already has one.
async fn queue_run(
    transaction: &mut PgTransaction<'_>,
    command: &CaptureCommand,
) -> Result<bool, ConsumeError> {
    let source = match &command.source {
        CaptureSource::Url(url) => url_source(transaction, command, url).await?,
        CaptureSource::Blob(blob) => blob_source(transaction, command, blob).await?,
    };
    let inserted = sqlx::query(
        "insert into extractor.extraction_runs
             (run_id, command_id, operation_id, owner_id, correlation_id, source_id,
              status, policy_version, normalizer_version, parser_version, queued_at,
              blob_owner, blob_media_type, blob_length_bytes, producer)
         values ($1, $2, $3, $4, $5, $6, 'queued', $7, $8, $9, transaction_timestamp(),
                 $10, $11, $12, $13)
         on conflict (command_id) do nothing",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(command.command_id)
    .bind(command.operation_id.0)
    .bind(command.tenant_id.user_id().0)
    .bind(command.correlation_id.to_string())
    .bind(source.source_id)
    .bind(source.policy_version)
    .bind(source.normalizer_version)
    .bind(source.parser_version)
    .bind(source.claim.as_ref().map(|claim| claim.owner.as_str()))
    .bind(source.claim.as_ref().map(|claim| claim.media_type.as_str()))
    .bind(source.claim.as_ref().map(|claim| claim.length_bytes))
    .bind(command.producer.as_str())
    .execute(&mut **transaction)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

async fn url_source(
    transaction: &mut PgTransaction<'_>,
    command: &CaptureCommand,
    url: &url::Url,
) -> Result<IntakeSource, ConsumeError> {
    let normalized = normalize(url.as_str(), &routing_policy())?;
    let normalized_url = normalized.normalized().as_str();
    let host = normalized
        .normalized()
        .host_str()
        .ok_or(ConsumeError::InvalidUrlScheme)?;
    refuse_removed_address(transaction, command, normalized_url).await?;
    let route = classify(&normalized);
    let source_id = sqlx::query_scalar::<_, uuid::Uuid>(
        "insert into extractor.sources
             (source_id, owner_id, original_url, normalized_url, canonical_url, host,
              classification, created_at)
         values ($1, $2, $3, $4, $4, $5, $6, transaction_timestamp())
         on conflict (owner_id, normalized_url) do update
             set canonical_url = excluded.canonical_url
         returning source_id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(command.tenant_id.user_id().0)
    .bind(normalized.original())
    .bind(normalized_url)
    .bind(host)
    .bind(route_name(route))
    .fetch_one(&mut **transaction)
    .await?;
    Ok(IntakeSource {
        source_id,
        claim: None,
        policy_version: "ssrf-v1",
        normalizer_version: "url-v1",
        parser_version: parser_version(route),
    })
}

/// Keeps an address away whose document the owner deleted.
///
/// Only a capture that the owner sent after the deletion brings it back. Any other one, for example of
/// a link in a synchronized post, gets a cancel, which ends its run before it starts.
async fn refuse_removed_address(
    transaction: &mut PgTransaction<'_>,
    command: &CaptureCommand,
    normalized_url: &str,
) -> Result<(), ConsumeError> {
    let sent_by_owner = command.producer.as_str() == "ratatoskr-platform";
    let owner = command.tenant_id.user_id().0;
    sqlx::query(
        "delete from extractor.removed_addresses
          where owner_id = $1 and address_digest = sha256(convert_to($2, 'UTF8'))
            and $3 and removed_at < $4::timestamptz",
    )
    .bind(owner)
    .bind(normalized_url)
    .bind(sent_by_owner)
    .bind(command.requested_at.to_string())
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "insert into extractor.operation_cancels (operation_id, owner_id, received_at)
         select $3, owner_id, transaction_timestamp() from extractor.removed_addresses
          where owner_id = $1 and address_digest = sha256(convert_to($2, 'UTF8'))
         on conflict do nothing",
    )
    .bind(owner)
    .bind(normalized_url)
    .bind(command.operation_id.0)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Records a peer-owned blob as a source and returns the command's claim for its run. The address
/// is the content-addressed URN, so the same user sending the same bytes again reuses one source row,
/// also when another service stored them. The row keeps the first service as its host and nothing
/// reads it back: the owner, media type and length of each command travel on the run it queues. The URL normalizer and the SSRF policy do not apply because
/// nothing is fetched.
async fn blob_source(
    transaction: &mut PgTransaction<'_>,
    command: &CaptureCommand,
    blob: &BlobRef,
) -> Result<IntakeSource, ConsumeError> {
    let length = i64::try_from(blob.length_bytes).map_err(|_| ConsumeError::InvalidArtifact)?;
    let address = format!("urn:ratatoskr:blob:sha256:{}", blob.digest.hex.as_str());
    let source_id = sqlx::query_scalar::<_, uuid::Uuid>(
        "insert into extractor.sources
             (source_id, owner_id, original_url, normalized_url, canonical_url, host,
              classification, created_at, source_kind, blob_digest_hex)
         values ($1, $2, $3, $3, $3, $4, 'blob', transaction_timestamp(), 'blob', $5)
         on conflict (owner_id, normalized_url) do update
             set canonical_url = excluded.canonical_url
         returning source_id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(command.tenant_id.user_id().0)
    .bind(address)
    .bind(blob.owner_service.as_str())
    .bind(blob.digest.hex.as_str())
    .fetch_one(&mut **transaction)
    .await?;
    Ok(IntakeSource {
        source_id,
        claim: Some(BlobClaim {
            owner: blob.owner_service.as_str().to_owned(),
            media_type: blob.media_type.as_str().to_owned(),
            length_bytes: length,
        }),
        policy_version: "peer-blob-v1",
        normalizer_version: "blob-v1",
        parser_version: "pdf-v1",
    })
}

/// Names the parser generation expected for a classified source at intake time.
const fn parser_version(route: SourceRoute) -> &'static str {
    match route {
        SourceRoute::Pdf => "pdf-v1",
        SourceRoute::YouTube => "youtube-v1",
        SourceRoute::HackerNews | SourceRoute::Reddit => "providers-v2",
        _ => "html-v2",
    }
}

async fn enqueue_queued_report(
    transaction: &mut PgTransaction<'_>,
    command: &CaptureCommand,
) -> Result<(), ConsumeError> {
    let mut envelope = EventEnvelope {
        event_id: EventId::new_v7(),
        event_type: OperationReported::event_type(),
        occurred_at: WireTimestamp::now(),
        producer: ProducerName::parse(PRODUCER)?,
        aggregate_id: command.operation_id.as_entity_ref(),
        correlation_id: command.correlation_id.clone(),
        causation_id: Some(EntityRef::parse(&format!(
            "command:{}",
            command.command_id
        ))?),
        tenant_id: Some(command.tenant_id),
        schema_version: EnvelopeSchemaVersion::CURRENT,
        payload: serde_json::Map::new(),
        extensions: Extensions::new(),
    };
    envelope.set_payload(&OperationReported {
        operation_id: command.operation_id,
        status: OperationStatus::Queued,
        stage: None,
        progress_percent: None,
        results: Vec::new(),
        error: None,
        warnings: Vec::new(),
        extensions: Extensions::new(),
    })?;
    Ok(outbox::enqueue(transaction, &OutboxMessage::event(&envelope)?).await?)
}

/// The form of an address that names its source, or `None` for one that no capture accepts.
#[must_use]
pub fn normalized_address(address: &str) -> Option<String> {
    let normalized = normalize(address, &routing_policy()).ok()?;
    Some(normalized.normalized().as_str().to_owned())
}

fn routing_policy() -> RoutingPolicy {
    RoutingPolicy {
        max_url_length: 8_192,
        allowed_ports: vec![80, 443],
    }
}

const fn route_name(route: SourceRoute) -> &'static str {
    match route {
        SourceRoute::GitHub => "github",
        SourceRoute::X => "x",
        SourceRoute::Instagram => "instagram",
        SourceRoute::Threads => "threads",
        SourceRoute::Reddit => "reddit",
        SourceRoute::HackerNews => "hacker_news",
        SourceRoute::YouTube => "youtube",
        SourceRoute::Pdf => "pdf",
        SourceRoute::GenericWeb => "generic_web",
    }
}
