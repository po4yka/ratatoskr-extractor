# Capture intake

How a capture command from the bus is checked before it becomes work. Platform and X send these commands.

## Command

- `cmd.content.capture.requested.v1` is a contracts `CommandEnvelope` whose payload is `ContentCaptureRequested` with exactly one of `url` or `blob`. A blob digest is sha256.
- Refused: a producer other than `ratatoskr-platform` or `ratatoskr-x`, a missing `tenant_id`, an `aggregate_id` that is not `operation:<operation_id>` of the payload, both or neither source, and the former flat command document.
- The bus does not deliver a refused command again. It writes no inbox row, and it produces no operation report.
- `ratatoskr_extractor_commands_total` counts the outcomes `applied`, `duplicate`, `rejected` and `failed`. `ratatoskr_extractor_cancels_total` counts the same outcomes of the cancel commands, which `event-pipeline.md` describes.

Tests: `crates/eventing/tests/decode.rs`, `crates/eventing/tests/command.rs`.

## Document fact

- A completed extraction enqueues `evt.content.document.extracted.v1` with the payload `ContentDocumentExtracted`.
- `document_blob` is the Document IR blob committed with the run. `aggregate_id` is `document:<document_id>`. Tenant and correlation come from the capture, and causation is `command:<command_id>`.
- A document that is too large for the bus is handled in `outbox-failure-classes.md`.

Tests: `crates/eventing/tests/completion.rs`.
