# Outbox failure classes

What happens to an outgoing message that the broker does not accept. The operator sees it in readiness and metrics, the user in the operation report.

## Transient failures

- A failure that is not permanent records the attempt, a safe class in `last_error` (`publish_failed`) and the next attempt time. The backoff doubles from 1 s and stops at 300 s.
- Such a row is never dead-lettered, whatever the number of attempts. It is published in the first pass that succeeds.

## Undeliverable messages

- A message whose serialized body exceeds the broker's `max_payload` minus 1 KiB is refused before it is sent, without waiting for an acknowledgement.
- The row gets `dead_lettered_at` and `payload_too_large` after one attempt. A message that cannot be serialized is treated the same way, as `payload_unserializable`.
- Later rows of the same pass are published without delay.

## Readiness

- `/health/ready` is 503 when a publish failed in the last pass that tried one, and the oldest unpublished publishable row has at least 3 attempts or is older than 300 seconds.
- It is 200 again after a pass that publishes every due row, or when no unpublished row is left. A pass that finds rows but none due changes nothing.
- An undeliverable row does not count. The unhealthy state does not stop the publisher.
- Metrics: `ratatoskr_extractor_outbox_publications_total`, `ratatoskr_extractor_outbox_undeliverable_total`, `ratatoskr_extractor_outbox_publisher_unhealthy_total`.

Tests: `crates/eventing/tests/outbox.rs`, `crates/eventing/tests/authorized_bus.rs`.

## Oversized documents

- When the serialized `evt.content.document.extracted.v1` envelope exceeds `bus.max_event_bytes` (default 8000000, accepted 65536 to 8388608), it is not enqueued.
- The operation report is then `partially_succeeded` with the warning `content.document.not_ingested`: "The document was extracted, but it is too large to add to the library." It keeps the `content.document` result.
- `ratatoskr_extractor_documents_not_ingested_total` counts these.

Tests: `crates/eventing/tests/completion.rs`.
