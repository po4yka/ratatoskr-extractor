//! Disposable `PostgreSQL` database per integration test.

use sqlx::AssertSqlSafe;
use sqlx::Executor as _;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

use crate::{Database, PersistenceError};

/// A disposable database with the extractor schema applied.
#[derive(Debug)]
pub struct TestDatabase {
    /// Connected extractor database.
    pub database: Database,
    name: String,
}

impl TestDatabase {
    /// Creates an isolated database and calls the production schema path.
    ///
    /// # Errors
    ///
    /// Returns [`PersistenceError`] when `PostgreSQL` or schema application fails.
    pub async fn create() -> Result<Self, PersistenceError> {
        let name = format!("extractor_test_{}", Uuid::now_v7().simple());
        let admin_url = admin_url();
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url)
            .await
            .map_err(PersistenceError::Connect)?;
        // The name is a fixed prefix plus a hex UUID generated above, and an identifier cannot
        // be a bind parameter.
        admin
            .execute(AssertSqlSafe(format!(r#"create database "{name}""#)))
            .await
            .map_err(PersistenceError::Query)?;
        admin.close().await;

        let options = admin_url
            .parse::<PgConnectOptions>()
            .map_err(PersistenceError::Connect)?
            .database(&name);
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .map_err(PersistenceError::Connect)?;
        let database = Database::from_pool(pool);
        database.apply_schema().await?;
        Ok(Self { database, name })
    }

    /// Drops the disposable database.
    ///
    /// # Errors
    ///
    /// Returns [`PersistenceError`] when cleanup fails.
    pub async fn cleanup(self) -> Result<(), PersistenceError> {
        self.database.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&admin_url())
            .await
            .map_err(PersistenceError::Connect)?;
        // `self.name` comes only from `create`: a fixed prefix plus a hex UUID.
        admin
            .execute(AssertSqlSafe(format!(
                r#"drop database if exists "{}" with (force)"#,
                self.name
            )))
            .await
            .map_err(PersistenceError::Query)?;
        admin.close().await;
        Ok(())
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "test-only database location is not process configuration"
)]
fn admin_url() -> String {
    match std::env::var("EXTRACTOR_TEST_DATABASE_URL") {
        Ok(value) => value,
        Err(_) => "postgres://extractor:extractor@127.0.0.1:5434/extractor".to_owned(),
    }
}
