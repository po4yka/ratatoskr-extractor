# Blob captures

A capture that names a PDF stored by the Telegram service instead of a URL. The user sees an ordinary capture operation.

## Queueing

- The source has the classification `blob`, the address `urn:ratatoskr:blob:sha256:<hex>` and the host `ratatoskr-telegram`. URL normalization and the network policy do not apply, and no fetch row is written.
- The run has the parser version `pdf-v1`.
- The same owner sending the same blob again reuses the source and gets a new run.
- The claim about the blob (owner, media type, length) belongs to the run, not to the shared source, so each run is checked against what its own command said.
- The schema refuses a blob source without a digest.

Tests: `crates/eventing/tests/command.rs`, `crates/persistence/tests/schema.rs`.

## Verification

The media type is checked first, then owner, digest and length in the Telegram root, then the PDF size limit. The verified bytes are copied into the extractor's own store and hashed again. The extractor never writes to the Telegram root.

| Problem | Failure class |
|---|---|
| media type other than `application/pdf` | `unsupported_media` |
| owner other than `ratatoskr-telegram` | `blob_owner` |
| no such file | `blob_missing` |
| the file cannot be read | `blob_unreadable` |
| digest or length differs, also after the copy | `blob_mismatch` |
| larger than the PDF input limit | `parse` |
| no text layer | `pdf_no_text_layer` |

None of these is retryable, and none enqueues a document fact.

On success the document address is the blob urn, provenance names the extractor-owned copy with the same digest, and the run has `raw_source` and `document_ir` artifacts. The outbox holds the document fact and a succeeded report.

Tests: `services/extractor/tests/blob_pdf_pipeline.rs`, `crates/blob-store/tests/verify.rs`.

## Peer root

- `blobs.telegram_root` (`RATATOSKR__BLOBS__TELEGRAM_ROOT`) defaults to `/mnt/nvme/ratatoskr/blobs/ratatoskr-telegram`. A relative path is refused, and the error names the key.
- The systemd unit lists the root under `ReadOnlyPaths` and adds the supplementary group `ratatoskr-telegram-blobs`.

Tests: `crates/core/tests/config.rs`.
