//! The blob roots of the services that may name stored bytes in a capture command.

use std::path::PathBuf;

use extractor_blob_store::{BlobStore, BlobStoreError};
use extractor_core::BlobConfig;
use ratatoskr_identifiers::BlobRef;

const TELEGRAM: &str = "ratatoskr-telegram";
const PLATFORM: &str = "ratatoskr-platform";

/// The peer blob stores, read and never written. The owner in a reference selects one of them.
#[derive(Debug, Clone)]
pub struct PeerBlobs {
    telegram: BlobStore,
    platform: BlobStore,
}

impl PeerBlobs {
    /// Names the roots of `config` without touching them: a root can be absent on a host that does
    /// not use its service.
    ///
    /// # Errors
    ///
    /// Returns [`BlobStoreError`] when an owner name violates the shared contract.
    pub fn new(config: &BlobConfig) -> Result<Self, BlobStoreError> {
        Ok(Self {
            telegram: BlobStore::new(&config.telegram_root).with_owner(TELEGRAM)?,
            platform: BlobStore::new(&config.platform_root).with_owner(PLATFORM)?,
        })
    }

    /// Verifies `reference` in the root of its owner and returns the path of its bytes.
    ///
    /// # Errors
    ///
    /// Returns [`BlobStoreError::WrongOwner`] for every other owner, and the error of
    /// [`BlobStore::verify`] otherwise.
    pub async fn verify(&self, reference: &BlobRef) -> Result<PathBuf, BlobStoreError> {
        let store = match reference.owner_service.as_str() {
            TELEGRAM => &self.telegram,
            PLATFORM => &self.platform,
            _ => return Err(BlobStoreError::WrongOwner),
        };
        store.verify(reference).await
    }
}
