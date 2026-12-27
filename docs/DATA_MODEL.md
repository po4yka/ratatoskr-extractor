# Extractor data model

## Owned schema: `extractor.*`

Implemented records:

- `sources`: owner, original/normalized/canonical URL, host, classification.
- `fetches`: final URL, status, media type, the encoding the header named, sizes, attempts, cache
  outcome and validators, time.
- `artifacts`: `BlobRef` fields of the raw source, Document IR, diagnostics and archived media.
- `extraction_runs`: versions, policy, lifecycle, operation/correlation, the service that sent the command, the
  blob claim of a blob capture, and the document of a run that succeeded.
- `removed_addresses`: the digests of the addresses whose documents an owner deleted, with the time.
- `blob_erasure_queue`: the digests of files whose rows are gone and that still have to be erased.
- `candidates`: extractor version, metrics, score, reasons, artifact relation, and the one selected
  marker of a run.
- `provider_resolutions`: the ordered provider, link-post, fallback and render-policy steps of a run.
- `media_archives`: accounting and expiry of archived YouTube media.
- `render_budgets`: the number of render commands published per UTC day.
- `operation_cancels`: the operations whose owner asked for a cancel in the last 8 days, also those
  that no run of this service belongs to.
- `outbox`, `inbox`: the messages to publish and the consumed commands. The crate
  `ratatoskr-service-runtime` defines both tables and deletes old rows, so no table refers to them.

Host-strategy learning remains planned and has no table.

## Constraints

Owner scope is mandatory. Content-addressed blobs are immutable. A run records its policy, normalizer and parser versions. No raw body is stored directly in relational rows. Cross-schema writes/foreign keys are forbidden.

Retention separates raw artifacts, derived IR, diagnostics, failed staging, and privacy deletion.
During development, schema changes edit `schema.sql` in place and disposable databases apply it.
