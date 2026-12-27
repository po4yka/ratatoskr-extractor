//! The internal routes for the library of a user: remove a document, and ask for a removed address.
//!
//! Platform calls them. It sends a removal again until the answer is `removed`.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use extractor_blob_store::BlobStore;
use extractor_eventing::normalized_address;
use extractor_persistence::{
    Removal, expire_media, file_erased, is_removed_address, remove_document, unused_files,
};
use ratatoskr_identifiers::{TenantRef, WireTimestamp};
use secrecy::SecretString;
use sqlx::PgPool;
use tokio::sync::{RwLock, RwLockReadGuard};

use crate::feed_reader::{authorized, json};
use crate::{AdmissionController, ProcessError};

/// The route that removes one document.
pub const REMOVAL_ROUTE: &str = "/internal/library/removals";
/// The route that says whether the user removed the document of an address.
pub const REMOVED_ADDRESS_ROUTE: &str = "/internal/library/removed-addresses/check";
/// Bytes of a request body.
const MAX_REQUEST_BYTES: usize = 16 * 1_024;
/// How long the erasure of files waits for the runs in progress. New runs wait behind it for that time.
const STORE_WAIT: Duration = Duration::from_secs(2);
/// How often the process looks for expired archives and for files that no row names.
pub const SWEEP_INTERVAL: Duration = Duration::from_mins(10);

/// Keeps the erasure of files apart from the runs.
///
/// A run stores a file first and writes the row that names it later. In between nothing says that the
/// file is in use, so files are erased only while no run works.
#[derive(Debug, Clone, Default)]
pub struct StoreGate(Arc<RwLock<()>>);

impl StoreGate {
    /// Held by a run for as long as it can store files or write their rows.
    pub async fn storing(&self) -> RwLockReadGuard<'_, ()> {
        self.0.read().await
    }
}

#[derive(Clone)]
struct Library {
    pool: PgPool,
    store: BlobStore,
    gate: StoreGate,
    admission: AdmissionController,
    secret: Arc<SecretString>,
}

/// Builds the router of the library routes. `gate` is the one that the worker holds.
pub fn library_router(
    pool: PgPool,
    store: BlobStore,
    gate: StoreGate,
    admission: AdmissionController,
    secret: Arc<SecretString>,
) -> Router {
    Router::new()
        .route(REMOVAL_ROUTE, post(remove))
        .route(REMOVED_ADDRESS_ROUTE, post(check_address))
        .with_state(Library {
            pool,
            store,
            gate,
            admission,
            secret,
        })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RemovalRequest {
    tenant: TenantRef,
    document_id: uuid::Uuid,
    requested_at: WireTimestamp,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AddressRequest {
    tenant: TenantRef,
    url: String,
}

/// Why a call has no answer.
enum Refusal {
    Unauthorized,
    InvalidRequest,
    Unavailable,
}

impl Refusal {
    fn response(&self) -> Response {
        let (status, error) = match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::InvalidRequest => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        };
        json(status, &serde_json::json!({ "error": error }))
    }
}

async fn remove(State(library): State<Library>, request: Request) -> Response {
    let request = match library.read::<RemovalRequest>(request).await {
        Ok(request) => request,
        Err(refusal) => return refusal.response(),
    };
    // Shutdown waits for a removal in progress.
    let Ok(_permit) = library.admission.try_admit() else {
        return Refusal::Unavailable.response();
    };
    match library.remove(&request).await {
        Ok(done) => {
            let state = if done { "removed" } else { "pending" };
            metrics::counter!("ratatoskr_extractor_library_removals_total", "outcome" => state)
                .increment(1);
            json(StatusCode::OK, &serde_json::json!({ "state": state }))
        }
        Err(error) => unavailable(&error),
    }
}

async fn check_address(State(library): State<Library>, request: Request) -> Response {
    let request = match library.read::<AddressRequest>(request).await {
        Ok(request) => request,
        Err(refusal) => return refusal.response(),
    };
    // An address that no capture accepts was never in the library.
    let removed = match normalized_address(&request.url) {
        Some(address) => {
            let owner = request.tenant.user_id().0;
            is_removed_address(&library.pool, owner, &address).await
        }
        None => Ok(false),
    };
    match removed {
        Ok(removed) => json(StatusCode::OK, &serde_json::json!({ "removed": removed })),
        Err(error) => unavailable(&error.into()),
    }
}

fn unavailable(error: &ProcessError) -> Response {
    tracing::error!(error = %error, class = "library_removal_failed", "a library request failed");
    Refusal::Unavailable.response()
}

impl Library {
    async fn read<T: serde::de::DeserializeOwned>(&self, request: Request) -> Result<T, Refusal> {
        if !authorized(&request, &self.secret) {
            return Err(Refusal::Unauthorized);
        }
        let body = axum::body::to_bytes(request.into_body(), MAX_REQUEST_BYTES)
            .await
            .map_err(|_| Refusal::InvalidRequest)?;
        serde_json::from_slice(&body).map_err(|_| Refusal::InvalidRequest)
    }

    /// Returns whether nothing of the document is left.
    async fn remove(&self, request: &RemovalRequest) -> Result<bool, ProcessError> {
        let removal = Removal {
            owner_id: request.tenant.user_id().0,
            document_id: request.document_id,
            requested_at: &request.requested_at.to_string(),
        };
        Ok(remove_document(&self.pool, removal).await?
            && erase_files(&self.pool, &self.store, &self.gate).await?)
    }
}

/// Deletes the expired archives of videos and erases every file that no row names any more.
///
/// Returns `false` when something is left, because a run works or a file cannot be removed.
///
/// # Errors
///
/// Returns an error when `PostgreSQL` rejects a statement.
pub async fn sweep_files(
    pool: &PgPool,
    store: &BlobStore,
    gate: &StoreGate,
) -> Result<bool, ProcessError> {
    expire_media(pool).await?;
    erase_files(pool, store, gate).await
}

async fn erase_files(
    pool: &PgPool,
    store: &BlobStore,
    gate: &StoreGate,
) -> Result<bool, ProcessError> {
    // Without a file to erase, the runs do not have to wait.
    if unused_files(pool).await?.is_empty() {
        return Ok(true);
    }
    let Ok(_alone) = tokio::time::timeout(STORE_WAIT, gate.0.write()).await else {
        return Ok(false);
    };
    let mut done = true;
    // Asked again: a run could have named one of the files meanwhile.
    for digest in unused_files(pool).await? {
        match store.remove_digest(&digest).await {
            Ok(()) => file_erased(pool, &digest).await?,
            Err(error) => {
                tracing::error!(error = %error, class = "erasure_failed", "a file that no row names stays");
                done = false;
            }
        }
    }
    Ok(done)
}
