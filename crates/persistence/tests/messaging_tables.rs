//! The outbox and the inbox of `schema.sql` are the tables that `ratatoskr-service-runtime` reads and
//! writes. The crate never applies its definition, so a new revision of it must be copied.

use extractor_persistence::test_support::TestDatabase;
use ratatoskr_service_runtime::SchemaName;
use sqlx::{AssertSqlSafe, PgPool};

/// The columns, the constraints and the indexes of the two tables in `schema`, without the name of
/// the schema.
async fn definition(pool: &PgPool, schema: &str) -> Result<Vec<String>, sqlx::Error> {
    let lines: Vec<String> = sqlx::query_scalar(
        "select format('column %s.%s %s null=%s default=%s identity=%s', table_name, column_name,
                       data_type, is_nullable, column_default, is_identity)
           from information_schema.columns
          where table_schema = $1 and table_name in ('outbox', 'inbox')
         union all
         select format('constraint %s.%s %s', r.relname, c.conname, pg_get_constraintdef(c.oid))
           from pg_constraint c join pg_class r on r.oid = c.conrelid
          where r.relnamespace = $1::regnamespace and r.relname in ('outbox', 'inbox')
         union all
         select indexdef from pg_indexes
          where schemaname = $1 and tablename in ('outbox', 'inbox')
          order by 1",
    )
    .bind(schema)
    .fetch_all(pool)
    .await?;
    Ok(lines
        .into_iter()
        .map(|line| line.replace(&format!("{schema}."), ""))
        .collect())
}

#[tokio::test]
async fn the_schema_holds_the_tables_of_the_runtime_crate() -> Result<(), Box<dyn std::error::Error>>
{
    let database = TestDatabase::create().await?;
    let pool = database.database.pool();
    let reference = SchemaName::parse("reference")?;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "create schema {reference}; {}",
        reference.table_definitions()
    )))
    .execute(pool)
    .await?;

    let mut stored = definition(pool, "extractor").await?;
    let own = stored.len();
    // The one addition of this service: the closed list of its subjects.
    stored.retain(|line| !line.starts_with("constraint outbox.outbox_subject_is_known "));
    assert_eq!(own, stored.len() + 1, "the closed list of subjects exists");
    assert_eq!(stored, definition(pool, "reference").await?);
    database.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn no_table_refers_to_a_message_that_is_deleted_after_some_days()
-> Result<(), Box<dyn std::error::Error>> {
    let database = TestDatabase::create().await?;
    let references: Vec<String> = sqlx::query_scalar(
        "select format('%s refers to %s', c.conrelid::regclass, c.confrelid::regclass)
           from pg_constraint c join pg_class target on target.oid = c.confrelid
          where c.contype = 'f' and c.connamespace = 'extractor'::regnamespace
            and target.relname ~ '^(inbox|outbox)'
          order by 1",
    )
    .fetch_all(database.database.pool())
    .await?;
    assert_eq!(references, Vec::<String>::new());
    database.cleanup().await?;
    Ok(())
}
