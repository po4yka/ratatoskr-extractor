# Extractor interfaces

## Inbound

`cmd.content.capture.requested.v1`, a `CommandEnvelope` from `ratatoskr-event-envelope` whose
producer is `ratatoskr-platform` or `ratatoskr-x`, whose `tenant_id` is required (`user:<uuid>`) and
whose `aggregate_id` is `operation:<operation_id>`. The extractor refuses an envelope whose aggregate
disagrees with the payload operation. The payload is `ContentCaptureRequested` from
`ratatoskr-document-contracts`: `operation_id`, `idempotency_key` (the SHA-256 of the caller's
idempotency string) and exactly one source, either `url` (an `http` or `https` address) or `blob` (a
`BlobRef` that the Telegram service or Platform owns). A command that is not decodable, names the wrong
producer or omits the tenant is acknowledged and dropped (the poison disposition), never redelivered.

A blob capture reads the bytes from the blob root of the owner in the reference
(`blobs.telegram_root` or `blobs.platform_root`), verifies SHA-256 and length against the reference,
and copies them into the extractor's own store; only `application/pdf` is extracted. The source address is `urn:ratatoskr:blob:sha256:<hex>`, the host is
the service that stored the bytes first, no fetch happens, and the run records no `extractor.fetches`
row. Failure classes for a blob run are `blob_owner`, `blob_missing`, `blob_mismatch`, `blob_unreadable`,
`unsupported_media`, `pdf_encrypted`, `pdf_no_text_layer` and `parse`. The claim (owner, media type
and length) belongs to the run that its command queued, so every run is verified against its own
command and never against an earlier capture of the same digest.

A failed run reports one of five public codes in the error of its operation report, chosen from the
run's failure class: `content.extraction.no_text_layer` (`pdf_no_text_layer`),
`content.extraction.encrypted` (`pdf_encrypted`), `content.extraction.unsupported_media`
(`unsupported_media`), `content.extraction.source_unavailable` (`blob_owner`, `blob_missing`,
`blob_unreadable`, `blob_mismatch`) and `content.extraction.failed` (every other class, including
`parse`). The class names stay operator-only: they live in `extractor.extraction_runs.last_error_class`
and the logs, never in the report.

`cmd.platform.operation.cancel_requested.v1`, a `CommandEnvelope` whose producer is
`ratatoskr-platform` and whose payload is `PlatformOperationCancelRequested` from
`ratatoskr-operation-contracts`. The extractor receives the cancels of all operations and records each
one. It stops only runs of the named operation that belong to the tenant of the command. See
[Cancel](specs/event-pipeline.md#cancel).

`POST /internal/feeds/read` on the loopback listener `api.bind` reads one feed for Platform and
answers with its entries. It exists only when its service secret is set. See
[Feed reader](specs/feed-reader.md).

On the same listener, `POST /internal/library/removals` removes a document that a user deleted, with
its rows and files, and `POST /internal/library/removed-addresses/check` says whether the user removed
the document of an address. See [Removal of a document](specs/library-removal.md).

## Outbound

`evt.content.document.extracted.v1` carries `ContentDocumentExtracted`: the `document` inline, and
`document_blob`, the extractor-owned Document IR blob (the same `BlobRef` the operation report
carries). Its envelope names `aggregate_id` `document:<document_id>`, the capture command's
correlation, `command:<command_id>` as causation, and the owning tenant.

The `document_id` is derived, never minted per run: `stable_document_id(owner, content_digest)` is the first 16 bytes of SHA-256 over `"ratatoskr.document.v1\0"`, the owner's UUID bytes and the lowercase hexadecimal content digest, as an RFC 9562 version 8 UUID, and the content digest covers the text blocks only. Two operations over the same bytes for the same owner share one `document_id` (each with its own event and its own operation report), a re-extraction with changed text is a new document, and the same text for another owner is another document (XR-021 CONTRACTS.md R5-02).
`evt.platform.operation.reported.v1` carries queued, running, succeeded, partially succeeded, failed, or
cancelled operation facts and extractor-owned `BlobRef` values. A document of a capture from
`ratatoskr-platform` is reported as `running` with the stage `analysis`, and its fact carries
`operation_id`: Knowledge ends that operation. See [Completion](specs/event-pipeline.md#completion). No local filesystem path crosses the boundary.

`cmd.content.render.requested.v1` is the extractor-internal command to the browser worker; its
results return on `evt.content.render.completed.v1` and `evt.content.render.failed.v1`. These three
subjects are not registered contracts.

## Bus identity

The extractor holds one nkey identity that may consume `ratatoskr_extractor_capture`
and `ratatoskr_extractor_operation_cancels`, read
`ratatoskr_extractor_render_awaits`, and publish the two facts above plus the render command. It
creates no stream, consumer or bucket; Edge provisions them (`deploy/README.md`). Its connections reply
on the inbox prefix `_INBOX_extractor`, and the browser worker's on `_INBOX_extractor_browser_worker`;
each stanza subscribes to that prefix and nothing else.

Render concurrency is limited to one in-flight request per process:
`ratatoskr_extractor_render_awaits` is a single shared durable with no acknowledgement, so every
completion it delivers is consumed whichever request polled it. A second concurrent render, or a
second extractor process on the same durable, would drop completions meant for the other request and
time out. The worker runs several captures at once, so `RenderBus` lets one request through at a time.

## Internal boundaries

- `SafeFetcher` (`crates/safe-fetch`): one safe HTTP transaction sequence with limits and conditional
  cache.
- `extractor_feeds::parse` (`crates/feeds`): the bytes of one feed or web page into bounded entries or
  the feeds that the page names; it never fetches.
- Source adapters (`crates/providers`, `crates/youtube`, `crates/pdf`): provider-native or
  format-specific conversion (Hacker News, Reddit, YouTube transcripts, direct PDF).
- Candidates and evaluator (`crates/document-ir`): candidates from one parsed document, and a
  deterministic score with reasons and a threshold.
- `RenderExecutor` (`services/browser-worker`): isolated final DOM/network evidence, not
  interpretation.
- `BlobStore` (`crates/blob-store`): content-addressed put/get/verify.

## Rules

Commands and events are idempotent and versioned. Errors distinguish policy, invalid input, unavailable source, resource limit, parser, browser, and transient dependency failures. Raw URLs and content are not logged. Browser requests cannot silently inherit provider credentials.

The command inbox, owned state, and initial report commit together. Successful fetch/Document IR
facts and both terminal outbox rows commit together. The relay marks a row published only after
JetStream acknowledges it.
