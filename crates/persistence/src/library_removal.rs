//! Removal of one document of the library: its rows, the queue of its files, its addresses.

use sqlx::PgPool;
use uuid::Uuid;

use crate::PersistenceError;

/// A request of a user to remove one document.
#[derive(Debug, Clone, Copy)]
pub struct Removal<'a> {
    /// Owner of the document.
    pub owner_id: Uuid,
    /// Document that the user deleted.
    pub document_id: Uuid,
    /// When the user asked, as RFC 3339. A capture that came later stays.
    pub requested_at: &'a str,
}

/// Deletes the rows of a document and queues the files that they named.
///
/// Returns `false`, and changes nothing, while a capture of the owner from before the request has not
/// ended: it can still end with the same document.
///
/// # Errors
///
/// Returns an error when `PostgreSQL` rejects a statement.
pub async fn remove_document(
    pool: &PgPool,
    removal: Removal<'_>,
) -> Result<bool, PersistenceError> {
    remove_rows(pool, removal)
        .await
        .map_err(PersistenceError::Query)
}

async fn remove_rows(pool: &PgPool, removal: Removal<'_>) -> Result<bool, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let unfinished: bool = sqlx::query_scalar(
        "select exists (select 1 from extractor.extraction_runs
                         where owner_id = $1 and queued_at <= $2::timestamptz
                           and status in ('queued', 'running'))",
    )
    .bind(removal.owner_id)
    .bind(removal.requested_at)
    .fetch_one(&mut *transaction)
    .await?;
    if unfinished {
        return Ok(false);
    }
    // A failed capture of the same address has no document, but it can have stored the page.
    let (runs, sources): (Vec<Uuid>, Vec<Uuid>) = sqlx::query_as(
        "with earlier as (
             select run_id, source_id, document_id from extractor.extraction_runs
              where owner_id = $1 and queued_at <= $2::timestamptz
         ), sources as (
             select distinct source_id from earlier where document_id = $3
         )
         select coalesce(array_agg(run_id), '{}'), coalesce(array_agg(distinct source_id), '{}')
           from earlier join sources using (source_id)
          where document_id = $3 or document_id is null",
    )
    .bind(removal.owner_id)
    .bind(removal.requested_at)
    .bind(removal.document_id)
    .fetch_one(&mut *transaction)
    .await?;
    for statement in [
        "insert into extractor.blob_erasure_queue (digest_hex)
         select distinct digest_hex from extractor.artifacts where run_id = any($1)
         on conflict do nothing",
        "delete from extractor.candidates where run_id = any($1)",
        "delete from extractor.provider_resolutions where run_id = any($1)",
        "delete from extractor.media_archives where run_id = any($1)",
        "delete from extractor.fetches where run_id = any($1)",
        "delete from extractor.artifacts where run_id = any($1)",
        "delete from extractor.extraction_runs where run_id = any($1)",
    ] {
        sqlx::query(statement)
            .bind(&runs)
            .execute(&mut *transaction)
            .await?;
    }
    // A capture that came later says that the user wants the address again. Another document of the
    // address says nothing: a feed would still bring the text back that the user deleted.
    sqlx::query(
        "insert into extractor.removed_addresses (owner_id, address_digest, removed_at)
         select s.owner_id, sha256(convert_to(s.normalized_url, 'UTF8')), $2::timestamptz
           from extractor.sources s
          where s.source_id = any($1) and s.source_kind = 'url'
            and not exists (select 1 from extractor.extraction_runs r
                             where r.source_id = s.source_id and r.queued_at > $2::timestamptz)
         on conflict (owner_id, address_digest) do update
             set removed_at = greatest(removed_addresses.removed_at, excluded.removed_at)",
    )
    .bind(&sources)
    .bind(removal.requested_at)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "delete from extractor.sources s
          where s.source_id = any($1)
            and not exists (select 1 from extractor.extraction_runs r
                             where r.source_id = s.source_id)",
    )
    .bind(&sources)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// Queues a stored file that gets no row. It is erased when no other row names it.
///
/// # Errors
///
/// Returns an error when `PostgreSQL` rejects the statement.
pub async fn queue_file(
    executor: impl sqlx::PgExecutor<'_>,
    digest_hex: &str,
) -> Result<(), PersistenceError> {
    sqlx::query(
        "insert into extractor.blob_erasure_queue (digest_hex) values ($1)
         on conflict do nothing",
    )
    .bind(digest_hex)
    .execute(executor)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Returns the queued files that no row names. The others stay queued until their last row goes.
///
/// Erase them only while no run works: a run stores a file before it writes the row that names it.
///
/// # Errors
///
/// Returns an error when `PostgreSQL` rejects the query.
pub async fn unused_files(pool: &PgPool) -> Result<Vec<String>, PersistenceError> {
    sqlx::query_scalar(
        "select digest_hex from extractor.blob_erasure_queue q
          where not exists (select 1 from extractor.artifacts a where a.digest_hex = q.digest_hex)
          order by queued_at",
    )
    .fetch_all(pool)
    .await
    .map_err(PersistenceError::Query)
}

/// Ends the erasure of a file that is gone.
///
/// # Errors
///
/// Returns an error when `PostgreSQL` rejects the statement.
pub async fn file_erased(pool: &PgPool, digest_hex: &str) -> Result<(), PersistenceError> {
    sqlx::query("delete from extractor.blob_erasure_queue where digest_hex = $1")
        .bind(digest_hex)
        .execute(pool)
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Whether the owner deleted the document of `normalized_url` and has not sent the address again.
///
/// # Errors
///
/// Returns an error when `PostgreSQL` rejects the query.
pub async fn is_removed_address(
    pool: &PgPool,
    owner_id: Uuid,
    normalized_url: &str,
) -> Result<bool, PersistenceError> {
    sqlx::query_scalar(
        "select exists (select 1 from extractor.removed_addresses
                         where owner_id = $1 and address_digest = sha256(convert_to($2, 'UTF8')))",
    )
    .bind(owner_id)
    .bind(normalized_url)
    .fetch_one(pool)
    .await
    .map_err(PersistenceError::Query)
}
