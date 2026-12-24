# Event pipeline

How a capture command becomes one durable run, and how its result leaves the service. `outbox-failure-classes.md` covers failed publication.

## Intake

- Commands are consumed at least once, from the start of the stream, so a command published before the consumer existed is not lost.
- The inbox row, the source, the queued run and the `queued` operation report commit in one transaction. The command id is the deduplication key: a repeated command gives one inbox row and one run. The inbox forgets a command after 8 days, one day after the streams do. The run keeps it: `command_id` is unique in `extraction_runs` and identifies the run, so a repetition after that time gives no second run, also when the operation has ended.
- No network or parser work runs while that transaction is open.
- The run stores the parser version of its class: `html-v2`, `pdf-v1`, `youtube-v1` or `providers-v2`. The number rises when the same bytes can give another document. The provider class follows the HTML class, because a link post is read by the HTML converter. The version is a record and never a key: it is not in the document id, and a repeated capture is not compared with an earlier run.
- A database failure leaves the command for redelivery, after 2 seconds and then after twice as long each time, up to 5 minutes. A capture is given up after 12 deliveries, so a database that is down for less than about 20 minutes loses none.

Tests: `crates/eventing/tests/inbox.rs`, `services/extractor/tests/command_pipeline.rs`.

## Runs

- A worker claims a run with a lease of `bus.worker_lease_seconds`, oldest first. A run whose lease expired can be claimed again. The worker renews the lease three times per period while the run is in progress, so a run longer than one period is not started twice. The claim carries the owner and the classification, so routing needs no second read.
- States: `queued`, `running`, `succeeded`, `failed`, `cancelled`. A second completion of a finished run changes nothing.
- At most `worker.max_parallel_runs` runs (4) are in progress. A slow page therefore does not hold up the captures after it. Runs can end in another order than they were queued.
- A failed run is not tried again. `retryable` in the report tells the client whether a new capture can help; it is true only for transport, DNS, timeout and overload failures of a fetch.

## Memory

- The runs in progress share `worker.memory_budget_bytes` (512 MiB). A run waits for its part before it reads stored bytes to parse them, and returns it when its result is committed. It holds nothing while it fetches, waits for the browser or archives media.
- The part is an estimate from the size of the input, a page, a provider payload or a caption track: 800 times its bytes up to 160 MiB, or 72 times its bytes when that is more. The size does not show how dense a page is, and a page of very short blocks needs the most. So at most three pages above 200 KiB are parsed at the same time. A PDF takes the whole budget, because the size of compressed streams does not show what the parser needs.
- A part above the budget counts as the whole budget. Such a run is not refused: it waits until no other run parses.
- Runs get memory in the order in which they asked. A run returns its old part before it asks for a new one, so runs never block each other.
- The budget belongs to the process. A worker that starts again after a failure still counts the parsers of its former runs, because a parser thread cannot be stopped.
- The estimate does not limit the allocator. The hard limit is `MemoryMax` of the systemd unit, which also sets `MALLOC_ARENA_MAX=2`; without that setting glibc keeps several times the memory that is in use.

Tests: `services/extractor/tests/parallel_runs.rs`.

## Cancel

- `cmd.platform.operation.cancel_requested.v1` of `ratatoskr-platform` asks to stop one operation. Its owner is the tenant of the command. A run of another owner is not affected.
- The cancel is recorded in `extractor.operation_cancels` whether or not a run of the operation exists, because it can arrive before the capture command, and because it does not say which service runs the operation. A record is kept for 8 days, one day longer than the streams keep a message.
- A run that has not started ends at once. A capture command that arrives after the cancel of its operation gives a run that is already `cancelled`, and no `queued` report.
- A run in progress is stopped by its worker, which looks for a cancel before it starts the run and then every second. The run becomes `cancelled` after its work has stopped, and its slot takes the next run.
- The state and the operation report `cancelled` commit in one transaction. The report has no result and no error. No document fact is published.
- A cancel that is recorded before the result commits withholds the result.
- A result that was committed first stands: a later cancel changes nothing and reports nothing. The analysis that may still run is stopped by its own service. Media archival starts after the result, so a cancel does not stop it.
- Two things outlive the stop, and nobody reads their result. A parser thread cannot be interrupted, and it holds its part of the memory budget until it ends. A page that the browser already renders is rendered to the end, and no other render of this process starts before that.
- Bytes that the run had stored stay in the blob store. The staging file of an unfinished write is removed.

Tests: `crates/eventing/tests/cancel.rs`, `crates/eventing/tests/authorized_bus.rs`, `services/extractor/tests/parallel_runs.rs`, `crates/blob-store/tests/store.rs`.

## Completion

- One transaction commits the run state, fetches, artifacts, candidates, provider steps and the outbox rows, or none of them. An intermediate fetch of a multi-step run is recorded when it is used.
- A success has exactly one selected candidate, a rejection has none, and both have at least one candidate. A path with one strategy commits the same facts as one with three.
- Each successful network request that led to a result has its own fetch row. A failed request leaves only the failure class.
- Facts live only in the `extractor` schema. Rows hold blob references, never bodies.
- The outbox gets `evt.content.document.extracted.v1` and `evt.platform.operation.reported.v1`. The report's result kind is `content.document`.
- A capture of `ratatoskr-platform` lasts until its analysis ends. The fact carries `operation_id`, and the report is `running` with the stage `analysis`. The consumer of the fact reports the end. The run itself is `succeeded`.
- A capture of `ratatoskr-x` ends here: the fact has no `operation_id`, and the report is `succeeded`.
- When the fact is not published because it is too large, no consumer can end the operation, so the report is `partially_succeeded` for every producer.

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

- The relay, the outbox and the inbox are those of `ratatoskr-service-runtime`. Its [spec](https://github.com/po4yka/ratatoskr-contracts/blob/main/docs/specs/service-runtime.md) has the leases, the delays and the restart of a task that stopped.
- A pass takes at most `bus.outbox_batch_size` messages, and the relay looks for new ones every `bus.poll_interval_ms`. A message that fails does not hold up the later ones. The message id is random and is also the `Nats-Msg-Id`.
- A published message stays in the table for 24 hours. Waiting and undeliverable messages stay until they are published or a person removes them. No table refers to a row of the outbox or the inbox.

Tests: `crates/eventing/tests/outbox.rs`, `crates/persistence/tests/messaging_tables.rs`.
