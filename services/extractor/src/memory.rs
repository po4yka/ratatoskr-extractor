//! The memory that parsers may use together, shared by all runs in progress.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

/// Peak memory of a text run per input byte, from the read of the artifact to the commit. Measured
/// up to 70, for a windows-1251 page of 1 MB: its text doubles in UTF-8, and the published event
/// exists as a JSON tree and as text. A larger page needs less, about 30.
const TEXT_RUN_FACTOR: u64 = 72;
/// One permit of the semaphore. Permits are `u32`, so bytes would end at 4 GiB.
const UNIT_BYTES: u64 = 1_024;

/// The memory that all parsers of the process may be expected to use at the same time.
///
/// It is an estimate made before the bytes are read, not an allocator limit; the cgroup of the
/// service stays the hard limit.
#[derive(Debug, Clone)]
pub struct MemoryBudget {
    free: Arc<Semaphore>,
    units: u32,
}

/// The part of a [`MemoryBudget`] that one run holds. It returns to the budget on drop.
#[derive(Debug)]
pub struct RunMemory {
    budget: MemoryBudget,
    held: Mutex<Option<Arc<OwnedSemaphorePermit>>>,
}

impl MemoryBudget {
    /// Creates a budget of `bytes`.
    #[must_use]
    pub fn new(bytes: u64) -> Self {
        let units = units(bytes);
        Self {
            free: Arc::new(Semaphore::new(usize::try_from(units).unwrap_or(usize::MAX))),
            units,
        }
    }

    /// Creates a budget that no run can exhaust, for tests that drive one run.
    #[doc(hidden)]
    #[must_use]
    pub fn unlimited() -> Self {
        Self::new(u64::MAX)
    }

    /// Returns the account of one run, which holds nothing yet.
    #[must_use]
    pub fn for_run(&self) -> RunMemory {
        RunMemory {
            budget: self.clone(),
            held: Mutex::new(None),
        }
    }
}

impl RunMemory {
    /// Waits until `bytes` are free and holds them in place of what this run held before.
    ///
    /// The old part is returned first. A run never waits while it holds memory, so two runs cannot
    /// wait for each other. More than the whole budget counts as the whole budget: such a run waits
    /// until it is alone, and is not refused. Waiting runs are served in the order they came.
    pub async fn reserve(&self, bytes: u64) {
        let mut held = self.held.lock().await;
        *held = None;
        let units = units(bytes).min(self.budget.units);
        // The semaphore is never closed, so the only failure cannot happen.
        *held = Arc::clone(&self.budget.free)
            .acquire_many_owned(units)
            .await
            .ok()
            .map(Arc::new);
    }

    /// Returns what this run holds to the budget.
    pub async fn release(&self) {
        *self.held.lock().await = None;
    }

    /// Runs `parser` on a blocking thread, which also holds the memory of this run until it ends.
    ///
    /// A thread cannot be stopped. When the run is cancelled, its parser goes on without anyone to
    /// read the result, and the budget must still count it.
    ///
    /// # Errors
    ///
    /// Returns the join error of a parser that panicked.
    pub async fn parse<T: Send + 'static>(
        &self,
        parser: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let held = self.held.lock().await.clone();
        tokio::task::spawn_blocking(move || {
            let _held = held;
            parser()
        })
        .await
    }

    /// Reads a stored text artifact once the memory to parse it is free.
    pub(crate) async fn read_text(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        let length = tokio::fs::metadata(path).await?.len();
        self.reserve(length.saturating_mul(TEXT_RUN_FACTOR)).await;
        tokio::fs::read(path).await
    }

    /// Reads a stored PDF once no other run is parsing. Its streams are compressed, so its length
    /// says nothing about the memory that the parser needs.
    pub(crate) async fn read_pdf(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        self.reserve(u64::MAX).await;
        tokio::fs::read(path).await
    }
}

fn units(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(UNIT_BYTES)).unwrap_or(u32::MAX)
}
