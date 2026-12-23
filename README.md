# Ratatoskr Extractor

`ratatoskr-extractor` turns external URLs and files into deterministic, provenance-preserving documents for Ratatoskr. Its core design is **fetch once, parse once, score deterministically, and escalate to a browser only when necessary**.

> **Status:** the implementation plan is complete: foundation, URL/SSRF policy,
> bounded retrieval with per-host pacing, parse-once HTML candidates, deterministic quality
> selection, Document IR, the durable PostgreSQL/JetStream pipeline, direct PDF extraction,
> Hacker News/Reddit adapters that fetch each source's native JSON once and resolve link posts
> through exactly one ordinary retrieval pass (with typed single-fallback degradation), the
> isolated browser worker with deterministic empty-shell escalation behind `render.enabled`,
> and the YouTube transcript adapter that resolves every documented URL form to one video
> identity, retrieves a caption track under an explicit language preference (manual preferred
> within a language), builds Document IR from transcript segments with extractor-owned timing
> diagnostics, and archives media only behind a gated, byte-capped, retention-bounded
> configuration, and an offline legacy-shadow comparison report with independent source-class
> recommendations. OCR and delegated platform routes remain planned; scanned PDFs without a text
> layer are recorded as an explicit degraded outcome.

> [!IMPORTANT]
> **Ratatoskr is in development.** No database holds data that has to survive a schema change.
> While this status holds, these two rules replace what the documents below plan:
>
> - the API and the database keep their first version. There is no `v2` and no later major
>   version.
> - the database has no migrations. One schema definition exists, and a schema change edits it in
>   place.
>
> Only the repository owner changes this status.

## Role in Ratatoskr

The legacy backend relies on a long fallback chain of overlapping HTTP, browser, sidecar, and LLM-driven scraper frameworks. Ratatoskr replaces that topology with one owned extraction pipeline and a separate, isolated Chromium process.

This repository provides two deployables:

```text
ratatoskr-extractor
ratatoskr-browser-worker
```

The extractor owns URL classification, safe retrieval, parsing, candidate generation, quality scoring, and canonical document construction. The browser worker owns Chromium lifecycle and rendered-DOM acquisition. Neither component performs summaries, embeddings, or semantic interpretation.

## Implemented workspace

```text
crates/core          typed configuration and startup errors
crates/telemetry     structured tracing and Prometheus recording
crates/url-routing   URL identity, source classification, and SSRF-safe DNS
crates/blob-store    extractor-owned content-addressed artifacts and BlobRef verification
crates/safe-fetch    pooled HTTP, redirects, limits, decoding, cache validation, and retry
crates/document-ir   bounded HTML5 parse-once candidates, quality selection, and shared Document IR
crates/pdf           bounded direct PDF text extraction into the shared Document IR
crates/providers     Hacker News and Reddit conversion into the shared Document IR
crates/youtube       bounded YouTube transcript conversion and identity
crates/render-job    typed render command and result messages for the browser worker
crates/persistence   finite PostgreSQL pool and the one editable extractor schema
crates/eventing      typed command inbox, leased worker records, outbox, and JetStream ACKs
crates/test-support  deterministic local network and storage fixtures
services/extractor   command consumer, fetch/parse worker, publisher, gated media archival, health,
                     and joined shutdown
services/browser-worker  isolated Chromium rendering for escalated jobs
tools/corpus         golden corpus, performance report, and legacy shadow comparison
fuzz                 separate Cargo workspace with the HTML, PDF, and URL fuzz targets
deploy               systemd unit, environment examples, and the database and bus grants
```

The service exposes only `/health/live`, `/health/ready`, `/metrics`, and `/version`; capture work
arrives through `cmd.content.capture.requested.v1`, not an HTTP fetch API.

## Target pipeline

```text
URL or file
  -> normalize and classify
  -> cache lookup
  -> SSRF-safe HTTP fetch
  -> MIME and source detection
  -> one DOM or document parse
  -> multiple in-memory extraction candidates
  -> deterministic quality scoring
  -> accept or browser escalation
  -> canonical Document IR
  -> content.document.extracted.v1
```

The ordinary path performs one network fetch. Candidate extractors compete over the same parsed document rather than independently downloading or rendering the source.

## Source classification

Routing happens before generic article extraction. Ordinary HTML articles, direct PDF extraction, PDF
files that the Telegram service stored, the Hacker News and Reddit adapters, and the YouTube
transcript adapter are implemented. Still planned:

- delegation of platform URLs to the GitHub, X, Instagram, Threads, Telegram, or AI-archive services.
  The router classifies GitHub, X, Instagram, and Threads hosts today, but the pipeline still fetches
  such a URL as a generic public page;
- user-supplied text and other file formats.

YouTube transcript timing stays extractor-owned: per-block time ranges live in a diagnostics
artifact keyed by block index beside the raw timed-text blob, so reprocessing needs no network.
Publishing timing through the shared block shape would be a coordinated contracts changeset in
`ratatoskr-contracts`, refused today by the workspace `document-ir` boundary for service-private
data. Archived media is off by default (`youtube.media.enabled`) and bounded by per-item and
total byte caps with retention-based cleanup under the `media_archives` accounting table.

Platform-specific services remain authoritative for authenticated account data. The extractor processes generic public content and files; it does not store provider credentials.

## Safe HTTP retrieval

The implemented retrieval layer uses `reqwest` with `rustls` and enforces:

- HTTP/HTTPS-only targets;
- DNS and redirect-hop SSRF checks;
- blocking of loopback, private, link-local, metadata, reserved, and unsafe address ranges;
- explicit distinction between DNS failures and policy blocks;
- response-size and decompression limits;
- connection pooling and keep-alive;
- global and per-host concurrency budgets;
- streaming hashes and MIME sniffing;
- bounded redirects and timeouts;
- `Retry-After`, ETag, and `Last-Modified` support;
- closed retry and failure classification.

Raw response metadata and body hashes are retained as provenance. Sensitive URL components are redacted from logs.

## Parse once, extract many

HTML is parsed once using an HTML5 parser. It yields headings and paragraphs with block-level raw-blob
provenance. Three deterministic candidates run over that same DOM:

- semantic `<article>` and `<main>` extraction;
- Readability-compatible extraction;
- text-density extraction;

Each candidate records bounded evidence and integer score components. The highest accepted score
wins; ties prefer semantic, readability, then density. JSON-LD and source-specific strategies remain
deferred.

## Canonical Document IR

Markdown is an output format, not the canonical internal representation. The extractor publishes
the shared `ratatoskr-document-contracts::Document`; its current block variants are:

```rust
pub enum DocumentBlock {
    Heading { block_id: BlockId, level: u8, text: String },
    Paragraph { block_id: BlockId, text: String },
}
```

The IR enables later generation of:

- sanitized reader HTML;
- Markdown exports;
- plain text for search and embeddings;
- bounded LLM context;
- block-level citations;
- future renderers without re-fetching the source.

Provider-specific information that cannot yet be represented remains available through raw blob references.

## Quality scoring

Acceptance is driven by deterministic, explainable signals rather than "first provider to return
text". Evaluator `quality_v1` assigns up to 1000 points from:

- text volume (300);
- paragraph distribution (200);
- non-link share (200);
- non-boilerplate share (200);
- title/body agreement (100).

Acceptance requires at least 120 normalized characters and a score of at least 350. Every terminal
transaction stores all three decisions and exactly one selected marker on success; a low-quality
failure stores three unselected decisions and no Document IR event.

An extraction result records the selected strategy and score explanation, for example:

```text
strategy = semantic
score = 0.68
text_characters = 132
reasons = ["accepted"]
```

Thresholds are calibrated against the committed offline golden corpus, not treated as permanent
magic constants. `tools/corpus` verifies canonical Document IR for HTML, direct PDF, Hacker News,
Reddit, and YouTube transcript cases; expected output changes require the explicit exact-case
`corpus-bless` command. Its performance baseline records throughput, p50/p95 latency, and native
maximum RSS, with a 768 MiB ceiling aligned to the extractor service `MemoryHigh` budget.

`shadow-report --check` separately compares web articles, YouTube transcripts, and X posts against
committed observations captured from the read-only legacy archive. It reports legacy/current success
rates, directional normalized-token content coverage, and block-kind statistics. A class receives
`approve` only when current success is non-inferior and every jointly successful sample meets its
coverage floor; an unsupported or regressed class is `hold`. This report does not switch traffic:
owner approval and a separate cutover change are mandatory.

## Browser escalation

The browser worker is invoked only when static retrieval cannot produce acceptable content. Today that
means an empty JavaScript shell whose direct extraction was rejected on quality. A host policy that
requires rendering and an authorized session-backed operation are not implemented.

The worker:

- reuses a Chromium process while isolating each job in a fresh context;
- blocks images, fonts, audio, and video;
- enforces navigation, resource, memory, CPU, and wall-clock limits;
- exits cleanly after `BROWSER_MAX_JOBS_PER_PROCESS` terminal jobs so its supervisor restarts it with fresh Chromium;
- returns rendered DOM, final URL, response metadata, and network evidence;
- does not run article interpretation or LLM agents.

Escalation passes one deterministic policy: the direct result was rejected on quality AND rendering is enabled AND empty-shell evidence AND the host permitted by `render.allowed_hosts` (empty list means unrestricted) AND the durable per-day budget in `render.max_escalations_per_day` still has capacity. A denied escalation publishes no render command and records which gate refused.

Browser control remains behind the replaceable `RenderExecutor` trait. Multiple expensive browser engines are not raced by default.

## Caching and strategy learning

`crates/safe-fetch` can revalidate a prior verified artifact with a conditional request, but the pipeline does not pass one yet, so each run downloads the source. Planned cache keys include normalized URL, redirect-resolved canonical URL, content hash, extractor version, and relevant request policy.

A bounded domain-strategy cache is planned and may record:

```text
host
preferred_strategy
success_rate
median_quality
p50_latency
p95_latency
browser_escalation_rate
last_failure_class
expires_at
```

This is an optimization hint, not an authority. Every result still passes the same validation gates.

## Data ownership

Raw bytes stay on the extractor host beneath its configured private content-addressed root. The
artifact is announced with the shared `BlobRef` contract, which carries owner, SHA-256 digest,
effective media type, and exact length. It carries no filesystem path and does not cause an HTTP
hop to local storage.

The editable `schema.sql` holds the inbox, run, fetch, artifact, candidate, and outbox records.
There is no migration ledger while the product remains in development.

## Events

Implemented bus subjects are:

```text
cmd.content.capture.requested.v1
evt.content.document.extracted.v1
evt.platform.operation.reported.v1
cmd.content.render.requested.v1        extractor to browser worker, internal
evt.content.render.completed.v1        browser worker to extractor, internal
evt.content.render.failed.v1           browser worker to extractor, internal
```

The capture command is a typed `CommandEnvelope` carrying `ContentCaptureRequested`: either a public
`url` or a `blob` reference to a PDF the Telegram service stored. A blob capture reads the bytes from
the Telegram blob root (`blobs.telegram_root`, read-only), verifies them against the reference and
extracts them through the same PDF path as a URL, with no network fetch. The document fact is the
contract wrapper `ContentDocumentExtracted` (the document plus the Document IR `BlobRef`).

The extractor and the browser worker each run under a narrow nkey identity and never create bus
topology: Edge provisions the streams, the fixed durables and the completions bucket, and a process
that finds one missing refuses to become ready. Each connection replies on its own inbox prefix,
`_INBOX_extractor` for the extractor and `_INBOX_extractor_browser_worker` for the worker, and the
identity may subscribe to nothing else, so a compromised service cannot read another service's
JetStream deliveries. See `deploy/README.md`.

Events are idempotent and correlated with Platform operations. Knowledge consumes accepted documents; it does not depend on extractor database tables.

The document identity is `stable_document_id(owner, content_digest)` (`crates/document-ir`): the first 16 bytes of SHA-256 over `"ratatoskr.document.v1\0"`, the owner's UUID bytes and the lowercase hexadecimal content digest, as an RFC 9562 version 8 UUID. The content digest covers the text blocks only, so neither the route (a URL or a Telegram blob) nor the source address changes it. Two operations over the same bytes for the same owner therefore each complete as their own operation, emit their own `evt.content.document.extracted.v1` and their own operation report, and name one `document:<id>`. A re-extraction whose text changed is a new document, and the same text for another owner is another document. A run row carries no document identity and a parser input carries the owner, so no code path can mint one.

### Outbox delivery

Every fact leaves through the transactional outbox, and a row ends in exactly one of three ways:

- published: the JetStream acknowledgement arrived and `published_at` is set;
- retried: any transient failure (broker unreachable, publish refused, acknowledgement timeout)
  records the attempt and a safe error class and backs off `min(300, 2^attempts)` seconds. A
  transient failure never dead-letters a row, so an outage of any length ends with the row
  published;
- undeliverable: the serialized envelope is larger than the connected server's `max_payload` minus
  1 KiB, which no retry can fix. The row gets `dead_lettered_at` and `last_error =
  'payload_too_large'` at once, the pass continues with the next row, and
  `ratatoskr_extractor_outbox_undeliverable_total{class}` counts it.

The broker limit is 8 MiB, set as `max_payload` in Platform's `ratatoskr.conf`. The extractor also
refuses to enqueue a `content.document.extracted.v1` whose serialized envelope exceeds
`bus.max_event_bytes` (default 8000000, accepted 65536 to 8388608): the operation report is then
`partially_succeeded` with the warning `content.document.not_ingested` and still names the extracted
document, so the user is not told about a success whose document Knowledge never receives.

`/health/ready` is 503 while the publisher is stuck: the last pass attempted a publish, at least one
publish failed, and the oldest unpublished row has failed three times or is older than 300 seconds.
It returns to 200 after a pass that publishes every due row or finds none. The relay never stops and
never exits because of it, and an undeliverable row never counts. A publish the broker refuses does
not reach the client as an error: it appears as a missing acknowledgement, so the only place the
reason shows is a `Publish Violation` line in the NATS server log.

## Observability

Implemented metrics are:

```text
ratatoskr_extractor_fetch_failures_total{failure_class}
ratatoskr_extractor_fetch_duration_seconds
ratatoskr_extractor_fetch_bytes_total{representation}
ratatoskr_fetch_results_total{cache}
ratatoskr_extractor_commands_total{outcome}
ratatoskr_extractor_outbox_publications_total{outcome}
ratatoskr_extractor_outbox_undeliverable_total{class}
ratatoskr_extractor_outbox_publisher_unhealthy_total{class}
ratatoskr_extractor_documents_not_ingested_total
ratatoskr_extractor_runs_total{outcome}
ratatoskr_extractor_parse_duration_seconds
```

Candidate-score, selected-strategy, and browser metrics do not exist yet; those facts are stored with
the run. The offline shadow report retains per-class comparison evidence without
adding a second production extraction path.

## Golden corpus and migration

Four minimized synthetic calibration fixtures cover semantic, noisy, malformed, and login HTML. The
committed offline corpus holds canonical expected Document IR for HTML, direct PDF, Hacker News,
Reddit, and YouTube transcript conversion. The repository also carries seeded HTML, PDF, and URL
cargo-fuzz targets and a bounded performance report. The remaining corpus expansion will cover:

- JavaScript applications;
- paywalls and consent walls;
- Russian, English, and French content;
- code-heavy articles and tables;
- long reads;
- deleted and error pages;
- anti-bot responses.

The legacy comparison is the offline `shadow-report`; no live traffic runs through both pipelines. A wider evaluation would also compare boilerplate, latency, network requests, browser launches, downloaded bytes, CPU time, and memory. Cutover proceeds by source class rather than waiting for universal support.

## Security invariants

1. Every target is validated before retrieval and after redirects.
2. Delegated browser work never receives unrelated provider credentials.
3. Response and decompression sizes are bounded.
4. Active content is never executed outside the isolated browser worker.
5. Raw content is treated as untrusted input.
6. LLMs are not part of the deterministic extraction path.
7. A failed or partial candidate cannot silently replace a previously verified document.
8. Logs and metrics do not expose secrets or sensitive query parameters.

## Non-goals

- Summarization, entity extraction, embeddings, or semantic search.
- GitHub account synchronization.
- X, Instagram, Threads, ChatGPT, Claude, or Telegram credential ownership.
- Stealth login automation or bypassing private-content access controls.
- Running every available scraper or browser in parallel.
- Treating Markdown as the sole source of truth.

## Implementation plan

The authoritative implemented-versus-planned sequence is
[`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md). The extraction surface, supported
provider/source adapters, browser worker, offline golden corpus, bounded fuzzing, performance
reporting, and offline legacy shadow comparison are implemented.

## Workspace integration

`ratatoskr-workspace` pins this repository as the `repos/extractor` gitlink, lists it in
`workspace.toml` and `workspace.lock`, and runs its harness checks over it: the port allocation, the
byte-equal copies of the NATS stanzas in `deploy/nats/identity*.conf`, the JetStream durables, and
the Edge upstreams. The native cross-service smoke of changeset XR-021 passed in its round 5; the
changeset record in `ratatoskr-workspace` names the commits it ran against. The extractor remains independently buildable and testable, including corpus
benchmarks that do not require the full system.

## Project status

The ordinary HTML service path, parser, deterministic evaluator, small calibration corpus, direct
PDF extraction with typed encrypted/pathological failure modes, the Hacker News/Reddit provider
adapters with link-post resolution and typed fall-through on provider response-content failures,
and the isolated browser worker (fresh isolated context per job, denied heavy subresources, SSRF
revalidation of every hop, finite budgets), plus offline corpus, fuzz, performance, and legacy
shadow-comparison evidence, are implemented. OCR for scanned PDFs remains planned.
