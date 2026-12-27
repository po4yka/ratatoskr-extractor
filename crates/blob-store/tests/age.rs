//! Removal of files by their age.

use std::time::{Duration, SystemTime};

use bytes::Bytes;
use extractor_blob_store::BlobStore;
use futures_util::stream;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The end of the first million seconds of the epoch.
const LONG_AGO: Duration = Duration::from_secs(1_000_000);

async fn store(
    blobs: &BlobStore,
    bytes: &'static [u8],
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let body = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(bytes))]);
    let reference = blobs.store("text/html", body).await?;
    Ok(blobs.resolve(&reference)?)
}

fn make_old(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::UNIX_EPOCH + LONG_AGO)
}

#[tokio::test]
async fn only_files_that_are_older_than_the_limit_go() -> TestResult {
    let root = extractor_test_support::TemporaryBlobRoot::create().await?;
    let blobs = BlobStore::new(root.path());
    let old = store(&blobs, b"old").await?;
    let new = store(&blobs, b"new").await?;
    make_old(&old)?;
    let limit = SystemTime::UNIX_EPOCH + LONG_AGO + Duration::from_secs(1);

    assert_eq!(blobs.remove_older_than(limit).await?, 1);

    assert!(!old.exists());
    assert!(new.exists());
    assert_eq!(blobs.remove_older_than(limit).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_file_that_is_stored_again_is_new_again() -> TestResult {
    let root = extractor_test_support::TemporaryBlobRoot::create().await?;
    let blobs = BlobStore::new(root.path());
    let page = store(&blobs, b"page").await?;
    make_old(&page)?;
    store(&blobs, b"page").await?;

    let limit = SystemTime::UNIX_EPOCH + LONG_AGO + Duration::from_secs(1);
    assert_eq!(blobs.remove_older_than(limit).await?, 0);
    assert!(page.exists());
    Ok(())
}

#[tokio::test]
async fn a_store_without_files_has_nothing_to_remove() -> TestResult {
    let root = extractor_test_support::TemporaryBlobRoot::create().await?;
    let blobs = BlobStore::new(&root.path().join("absent"));
    assert_eq!(blobs.remove_older_than(SystemTime::UNIX_EPOCH).await?, 0);
    Ok(())
}
