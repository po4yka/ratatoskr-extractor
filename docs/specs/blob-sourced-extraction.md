# Blob captures

A capture that names a stored PDF instead of a URL. The Telegram service stores a file that its bot received, and Platform stores a file that a client uploaded. The user sees an ordinary capture operation.

## Queueing

- The source has the classification `blob`, the address `urn:ratatoskr:blob:sha256:<hex>` and the owner of the blob as its host. URL normalization and the network policy do not apply, and no fetch row is written.
- The run has the parser version `pdf-v1`.
- The same user sending the same bytes again reuses the source and gets a new run, also when the other service stored them. The source keeps the first service as its host. Nothing reads that value back: the run names the service whose root is read.
- The service that stored the bytes is not part of the document. The same user gets the same `document_id` and the same Document IR for the same bytes from both.
- The claim about the blob (owner, media type, length) belongs to the run, not to the shared source, so each run is checked against what its own command said.
- The schema refuses a blob source without a digest.

Tests: `crates/eventing/tests/command.rs`, `crates/persistence/tests/schema.rs`.

## Verification

The media type is checked first, then the owner, which selects the root, then digest and length in that root, then the PDF size limit. Bytes that only the other root has are missing. The verified bytes are copied into the extractor's own store and hashed again. The extractor never writes to a peer root.

| Problem | Failure class |
|---|---|
| media type other than `application/pdf` | `unsupported_media` |
| owner other than `ratatoskr-telegram` or `ratatoskr-platform` | `blob_owner` |
| no such file, or no such root | `blob_missing` |
| the file cannot be read | `blob_unreadable` |
| digest or length differs, also after the copy | `blob_mismatch` |
| larger than the PDF input limit | `parse` |
| no text layer | `pdf_no_text_layer` |

None of these is retryable, and none enqueues a document fact.

On success the document address is the blob urn, provenance names the extractor-owned copy with the same digest, and the run has `raw_source` and `document_ir` artifacts. The outbox holds the document fact and a succeeded report.

Tests: `services/extractor/tests/blob_pdf_pipeline.rs`, `crates/blob-store/tests/verify.rs`.

## Peer roots

| Owner | Setting | Default |
|---|---|---|
| `ratatoskr-telegram` | `blobs.telegram_root` (`RATATOSKR__BLOBS__TELEGRAM_ROOT`) | `/mnt/nvme/ratatoskr/blobs/ratatoskr-telegram` |
| `ratatoskr-platform` | `blobs.platform_root` (`RATATOSKR__BLOBS__PLATFORM_ROOT`) | `/mnt/nvme/ratatoskr/blobs/ratatoskr-platform` |

- A relative path is refused, and the error names the key.
- The service starts without a root and does not create it. Only a capture that names it fails. A root that appears later is read without a restart.
- The systemd unit lists both roots under `ReadOnlyPaths`. It has the supplementary groups `ratatoskr-telegram-blobs` and `ratatoskr-platform-blobs`, and does not start while one of them does not exist.

Tests: `crates/core/tests/config.rs`, `services/extractor/tests/blob_pdf_pipeline.rs`.
