# Safe fetch

The one bounded path that retrieves a URL and stores its bytes under an extractor-owned content address. A second operation, `read`, returns a small body in memory and stores nothing; only the [feed reader](feed-reader.md) uses it.

## Time budget

- One absolute deadline covers DNS, pacing, connection, headers, redirects, retries and their delays, decompression and storage. A redirect or a retry does not restart it.
- Connect, first-byte, read-idle and total timeouts are separate limits. First-byte, read-idle and total expiry are separate errors; a connect timeout is a transport error.

| Limit | Default |
|---|---|
| `fetch.connect_timeout_ms` | 5000 |
| `fetch.first_byte_timeout_ms` | 10000 |
| `fetch.read_idle_timeout_ms` | 10000 |
| `fetch.total_timeout_ms` | 30000 |
| `fetch.max_wire_bytes` | 25 MiB |
| `fetch.max_decoded_bytes` | 50 MiB, not below the wire limit |
| `fetch.max_redirects` | 10 |
| `fetch.max_retries` | 2 |
| `fetch.global_concurrency` | 64 |
| `fetch.per_host_concurrency` | 8, not above the global limit |
| `fetch.per_host_min_interval_ms` | 0; the shipped example sets 500 |

## Redirects

- The HTTP client never follows a redirect by itself. For 301, 302, 303, 307 and 308 the location is resolved against the current URL, then normalized and checked like a new URL.
- A prohibited target gets no request. A missing location, a loop and too many hops are separate errors.
- No authorization, cookie or other ambient credential is sent, and no system proxy is used.

## Response body

- A declared length above the wire limit is refused before the body is read. Wire and decoded bytes are counted while they stream, and the fetch stops when either limit is crossed. The whole body is never needed in memory.
- `gzip`, `br` and `zstd` are decoded; any other encoding is an explicit error.
- The effective media type is `application/pdf` when the bytes start with `%PDF-`, `text/html` when they start with an HTML doctype or `<html`, and the declared type otherwise.

## Retries

- Retried: a transport failure, which includes a connect timeout and a TLS error, and the statuses 408, 429, 500, 502, 503 and 504.
- Never retried: a policy denial, a DNS failure, a timeout, a body limit, an unsupported or malformed encoding, and an artifact failure.
- The delay has full jitter up to 100 ms, doubled for each retry, and is at least `Retry-After` when the server sends a valid one. It never passes the operation deadline. `read` does not wait for a `Retry-After` beyond that deadline and returns the answer of the server; `fetch` ends as a timeout.
- One retry count covers the whole operation, redirects included.

## Admission and pacing

- The global and per-host limits are checked before DNS. Work over a limit is refused with an overload error and never queued.
- `fetch.per_host_min_interval_ms` spaces the starts of fetches to one host. A fetch whose slot is at or past its deadline fails with the total-deadline error and does not wait. A redirect hop takes a slot but does not wait for it.

## Evidence

- The result records the original, normalized and final URL, the redirects, the status, the declared and effective media type, the content encoding, `ETag`, `Last-Modified`, `Cache-Control`, wire and decoded byte counts, the digest, the attempts, the duration and the cache outcome (`fresh` or `revalidated`).
- Cookies, authorization values and authentication challenges are never recorded. The recorded URLs keep their query; telemetry never gets them.
- A `304 Not Modified` counts only when the caller gave a prior `BlobRef` and the stored bytes still match its digest and length. Otherwise the fetch fails with a cache-integrity error. The pipeline sends no validators today.
- `read` sends the validators that its caller gives and keeps no bytes, so its `304` means only that they are current. A `304` to a read without validators is a cache-integrity error.

## Artifacts

- Decoded bytes are written to a staging file and linked into place under their SHA-256 digest below `blobs.root`. The `BlobRef` carries the owner `ratatoskr-extractor`, the digest, the effective media type and the exact length.
- No filesystem path and no URL appears in a `BlobRef`, and no path leaves the repository boundary.
- Stored bytes never change. A digest path that holds different bytes is an error.
- A cancellation, timeout, stream error, limit or storage failure leaves no committed file and returns no `BlobRef`, and removes the staging file. Only a crash can leave one, until the next start. It has a name the service chose, so it can be removed without reading a name from the source.

Tests: `crates/safe-fetch/src/tests.rs`, `crates/safe-fetch/src/read/tests.rs`, `crates/blob-store/tests/store.rs`, `crates/blob-store/tests/verify.rs`, `crates/blob-store/tests/ownership.rs`.
