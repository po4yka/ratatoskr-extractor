//! Cancels of operations: recorded durably, applied to runs, and reported.
//!
//! A cancel and the claim or the intake of its run can overlap without seeing each other. Nothing
//! is lost then: the worker reads the recorded cancel before it starts a run and while it works.

use ratatoskr_event_envelope::{CommandEnvelope, CommandPayload as _};
use ratatoskr_identifiers::{OperationId, UserId};
use ratatoskr_operation_contracts::{OperationStatus, PlatformOperationCancelRequested};
use sqlx::{PgPool, PgTransaction};

use crate::completion::{CompletionContext, enqueue_end_report};
use crate::{CANCEL_SUBJECT, Completion, ConsumeError, Reception};

/// The one deployable that may ask for a cancel.
const ALLOWED_PRODUCER: &str = "ratatoskr-platform";
/// How long a cancel is kept. The streams keep a message for 7 days, so no capture command of the
/// operation can arrive later than this.
const RETENTION_DAYS: i32 = 8;

/// Consumes one cancel command delivery.
///
/// Records the cancel, also when no run of the operation exists yet, and ends the runs that have
/// not started. A run in progress ends only after its worker has stopped it. A command that names
/// another owner than the run has no effect on it.
///
/// # Errors
///
/// Returns [`ConsumeError`] when the command is invalid or persistence fails.
pub async fn consume_cancel(
    pool: &PgPool,
    subject: &str,
    payload: &[u8],
) -> Result<Reception, ConsumeError> {
    if subject != CANCEL_SUBJECT {
        return Err(ConsumeError::InvalidSubject);
    }
    let envelope = CommandEnvelope::from_json(payload)?;
    if envelope.command_type != PlatformOperationCancelRequested::command_type() {
        return Err(ConsumeError::InvalidCommandType);
    }
    if envelope.producer.as_str() != ALLOWED_PRODUCER {
        return Err(ConsumeError::ForeignProducer);
    }
    let owner = envelope
        .tenant_id
        .ok_or(ConsumeError::MissingTenant)?
        .user_id();
    let operation = envelope
        .payload_as::<PlatformOperationCancelRequested>()?
        .operation_id;

    let mut transaction = pool.begin().await?;
    let recorded = sqlx::query(
        "insert into extractor.operation_cancels (operation_id, owner_id, received_at)
         values ($1, $2, transaction_timestamp())
         on conflict (operation_id, owner_id) do nothing",
    )
    .bind(operation.0)
    .bind(owner.0)
    .execute(&mut *transaction)
    .await?
    .rows_affected()
        == 1;
    if recorded {
        sqlx::query(
            "delete from extractor.operation_cancels
              where received_at < transaction_timestamp() - make_interval(days => $1)",
        )
        .bind(RETENTION_DAYS)
        .execute(&mut *transaction)
        .await?;
        end_queued_runs(&mut transaction, operation, owner).await?;
    }
    transaction.commit().await?;
    Ok(if recorded {
        Reception::Applied
    } else {
        Reception::Duplicate
    })
}

/// Ends the runs of a cancelled operation that have not started, together with their reports.
/// Returns whether any run ended.
pub(crate) async fn end_queued_runs(
    transaction: &mut PgTransaction<'_>,
    operation: OperationId,
    owner: UserId,
) -> Result<bool, ConsumeError> {
    let ended = sqlx::query_as::<_, (uuid::Uuid, uuid::Uuid, uuid::Uuid, String)>(
        "update extractor.extraction_runs r
            set status = 'cancelled', completed_at = transaction_timestamp()
           from extractor.operation_cancels c
          where r.operation_id = $1 and r.owner_id = $2 and r.status = 'queued'
            and c.operation_id = r.operation_id and c.owner_id = r.owner_id
          returning r.command_id, r.operation_id, r.owner_id, r.correlation_id",
    )
    .bind(operation.0)
    .bind(owner.0)
    .fetch_all(&mut **transaction)
    .await?;
    let any = !ended.is_empty();
    for context in ended.into_iter().map(CompletionContext::from) {
        enqueue_end_report(transaction, &context, OperationStatus::Cancelled, None).await?;
    }
    Ok(any)
}

/// Whether the owner of `run_id` asked to cancel its operation, and the run has not ended.
///
/// # Errors
///
/// Returns [`ConsumeError`] when `PostgreSQL` cannot be read.
pub async fn cancellation_requested(
    pool: &PgPool,
    run_id: uuid::Uuid,
) -> Result<bool, ConsumeError> {
    Ok(sqlx::query_scalar(
        "select exists (
             select 1 from extractor.extraction_runs r
               join extractor.operation_cancels c
                 on c.operation_id = r.operation_id and c.owner_id = r.owner_id
              where r.run_id = $1 and r.status = 'running')",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await?)
}

/// Ends a run whose work has stopped as `cancelled`, together with its operation report.
///
/// A result that was committed first stands, and the call reports [`Completion::Duplicate`].
///
/// # Errors
///
/// Returns [`ConsumeError`] when persistence fails.
pub async fn cancel_run(pool: &PgPool, run_id: uuid::Uuid) -> Result<Completion, ConsumeError> {
    let mut transaction = pool.begin().await?;
    let ended = sqlx::query_as::<_, (uuid::Uuid, uuid::Uuid, uuid::Uuid, String)>(
        "update extractor.extraction_runs
            set status = 'cancelled', completed_at = transaction_timestamp(),
                claimed_until = null, claimed_by = null
          where run_id = $1 and status = 'running'
          returning command_id, operation_id, owner_id, correlation_id",
    )
    .bind(run_id)
    .fetch_optional(&mut *transaction)
    .await?
    .map(CompletionContext::from);
    let Some(context) = ended else {
        transaction.commit().await?;
        return Ok(Completion::Duplicate);
    };
    enqueue_end_report(&mut transaction, &context, OperationStatus::Cancelled, None).await?;
    transaction.commit().await?;
    Ok(Completion::Applied)
}
