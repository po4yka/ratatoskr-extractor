# Outbox failure classes

What happens to an outgoing message that the broker does not accept. The operator sees it in readiness and metrics, the user in the operation report.

The relay of `ratatoskr-service-runtime` does this work. Its [spec](https://github.com/po4yka/ratatoskr-contracts/blob/main/docs/specs/service-runtime.md) has the details; this file says what an operator of the extractor sees.

## Transient failures

- A failure that is not permanent records the attempt, the class `publish_failed` in `last_error` and the next attempt time. The wait starts at 2 s, doubles and stops at 300 s.
- Such a message is never given up, whatever the number of attempts. It is published in the first pass that succeeds.

## Undeliverable messages

- A message whose serialized body exceeds the broker's `max_payload` minus 1 KiB is refused before it is sent. It gets `undeliverable_at` and `payload_too_large` after one attempt.
- Later messages of the same pass are published without delay.

## Readiness and metrics

- The component `outbox` is down with `publish_failed` while the oldest waiting message has 3 failed attempts, or has failed and is older than 300 seconds. `/health/ready` is 503 then. Later messages that go out do not make it ready.
- An undeliverable message does not count. The relay goes on in both cases.
- `/metrics` has two gauges, counted in the database at each request: `ratatoskr_extractor_outbox_pending` and `ratatoskr_extractor_outbox_undeliverable`. An undeliverable message is lost work that only a person can repair. When the database does not answer, both lines are absent.

Tests: `crates/eventing/tests/outbox.rs`, `services/extractor/tests/admin.rs`.

## Oversized documents

- When the serialized `evt.content.document.extracted.v1` envelope exceeds `bus.max_event_bytes` (default 8000000, accepted 65536 to 8388608), it is not enqueued.
- The operation report is then `partially_succeeded` with the warning `content.document.not_ingested`: "The document was extracted, but it is too large to add to the library." It keeps the `content.document` result.
- `ratatoskr_extractor_documents_not_ingested_total` counts these.

Tests: `crates/eventing/tests/completion.rs`.
