# Event pipeline

How a capture command becomes one durable run, and how its result leaves the service. `outbox-failure-classes.md` covers failed publication.

## Intake

- Commands are consumed at least once, from the start of the stream, so a command published before the consumer existed is not lost.
- The inbox row, the source, the queued run and the `queued` operation report commit in one transaction. The command id is the deduplication key: a repeated command gives one inbox row and one run.
- No network or parser work runs while that transaction is open.
- The run stores the parser version of its class: `html-v2`, `pdf-v1`, `youtube-v1` or `providers-v2`. The number rises when the same bytes can give another document. The provider class follows the HTML class, because a link post is read by the HTML converter. The version is a record and never a key: it is not in the document id, and a repeated capture is not compared with an earlier run.
- A database failure leaves the command for redelivery.

Tests: `crates/eventing/tests/inbox.rs`, `services/extractor/tests/command_pipeline.rs`.

## Runs

- A worker claims a run with a lease of `bus.worker_lease_seconds`, oldest first, one run at a time. A run whose lease expired can be claimed again. The claim carries the owner and the classification, so routing needs no second read.
- States: `queued`, `running`, `succeeded`, `failed`. A second completion of a finished run changes nothing.
- A failed run is not tried again. `retryable` in the report tells the client whether a new capture can help; it is true only for transport, DNS, timeout and overload failures of a fetch.

## Completion

- One transaction commits the run state, fetches, artifacts, candidates, provider steps and the outbox rows, or none of them. An intermediate fetch of a multi-step run is recorded when it is used.
- A success has exactly one selected candidate, a rejection has none, and both have at least one candidate. A path with one strategy commits the same facts as one with three.
- Each successful network request that led to a result has its own fetch row. A failed request leaves only the failure class.
- Facts live only in the `extractor` schema. Rows hold blob references, never bodies.
- The outbox gets `evt.content.document.extracted.v1` and `evt.platform.operation.reported.v1`. The report's result kind is `content.document`.

Tests: `crates/eventing/tests/completion.rs`, `crates/persistence/tests/records.rs`.

## Public failure codes

The report of a failed run has a public code from this closed set, with a fixed safe message for each code. The internal class never appears in it.

| Internal class | Public code |
|---|---|
| `pdf_no_text_layer` | `content.extraction.no_text_layer` |
| `pdf_encrypted` | `content.extraction.encrypted` |
| `unsupported_media` | `content.extraction.unsupported_media` |
| `blob_owner`, `blob_missing`, `blob_unreadable`, `blob_mismatch` | `content.extraction.source_unavailable` |
| any other | `content.extraction.failed` |

Tests: `crates/eventing/tests/completion.rs`.

## Publication

- The publisher claims rows with a 30 s lease, at most `bus.outbox_batch_size` in a pass. A row is published only after JetStream acknowledges it. The message id is also the `Nats-Msg-Id`, so a repeated publish is deduplicated.
- The consumer, the worker and the publisher stop through one cancellation tree and are joined before shutdown completes.

Tests: `crates/eventing/tests/outbox.rs`, `services/extractor/tests/shutdown.rs`.
