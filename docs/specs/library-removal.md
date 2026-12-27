# Removal of a document

Two internal routes with which Platform removes a document that a user deleted from the library, and keeps it away. They are on the listener of [the feed reader](feed-reader.md), with the same credential. A request body holds at most 16 KiB, and an unknown field is refused.

## Remove a document

`POST /internal/library/removals` with `tenant` (`user:<uuid>`), `document_id` and `requested_at`, the time at which the user asked.

| Status | Answer | When |
|---|---|---|
| 200 | `{"state":"removed"}` | Nothing of the document is left, also when there was nothing |
| 200 | `{"state":"pending"}` | Something is left. The caller sends the same request again |
| 400 | `{"error":"invalid_request"}` | The body is not such an object |
| 401 | `{"error":"unauthorized"}` | The credential is missing or wrong |
| 503 | `{"error":"unavailable"}` | The database does not answer, or the process stops |

- The request takes the runs of this owner that ended with this document and were queued at or before `requested_at`, and the runs without a document of the same addresses, which can have stored the page. It deletes their rows, and the address when no run of it is left.
- A capture that was queued later stays, with its files. So an old request can be sent again after a restore.
- Another document of the same address stays. A page whose text changed is another document.
- The rows go first, and at once. A second request then only waits for the files.
- While a run of this owner from before `requested_at` is queued or running, the answer is `pending` and nothing changes, because that run can end with the same document.
- A file is content addressed and can belong to several runs and users. It is erased when no artifact row names it any more. `extractor.blob_erasure_queue` commits with the deletion of the rows and keeps the digest until the file is gone, also while another row still names it.
- A run stores a file before it writes the row that names it, so files are erased only while no run works. A request that has a file to erase waits 2 seconds for the runs in progress and then answers `pending`. New runs start after it.
- The process works the queue off at its start and every 10 minutes too, so the files also go when nobody repeats the request. When runs overlap without a break, the answer can stay `pending` for as long as they do.
- A run whose result is stored can still download its [video](youtube-transcripts.md). What it stores after the removal gets no row and is erased.

What this does not reach: the document fact in the outbox for 24 hours after it was published, the fact on the bus for 7 days, and a page that the browser worker rendered, in the store of that worker. The worker removes such a page at most about 1 hour and 10 minutes after it was rendered.

## Removed addresses

- The SHA-256 of the address of a removed document and `requested_at` go into `extractor.removed_addresses` of the owner, also when another document of the address stays. The address itself is not kept. An address with a capture that was queued after `requested_at` is not blocked, because the user sent it again.
- A PDF that came as a file has no address, so nothing blocks it. A second command of the same file that was sent before the removal and arrives after it brings the document back.
- `POST /internal/library/removed-addresses/check` with `tenant` and `url` answers `{"removed":true}` or `{"removed":false}`. The address is normalized as a capture does it. An address that no capture accepts is not removed. Platform asks before an automatic capture.
- A capture command of `ratatoskr-platform` that was issued after `requested_at` ends the block: the user sent the address again.
- Any other capture command of a removed address ends as `cancelled` before it makes a request. That is a link in a synchronized post, whose command comes from `ratatoskr-x`, or a command from before the deletion. It leaves its source row, with the plain address, and a cancelled run until the next removal of a document of that address.

`ratatoskr_extractor_library_removals_total` counts the outcomes `removed` and `pending`. No log line and no metric names a document or an address.

Tests: `services/extractor/tests/library_removal.rs`, `services/extractor/tests/parallel_runs.rs`.
