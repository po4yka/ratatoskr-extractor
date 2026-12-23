# Extractor engineering rules

> Last reviewed: 2026-12-23

This file holds the detailed rules that [`../AGENTS.md`](../AGENTS.md) points to. Read the section for
the part you change. `README.md` and `DEVELOPMENT.md` say which parts exist today.

## URLs and network

### Normalization and routing

- Keep the original URL apart from the normalized and canonical URL, so that the request stays
  auditable. A canonical URL that a page declares is untrusted until it passes the same policy.
- Normalize the scheme, host casing, default ports, fragments and the documented tracking parameters.
  Record the normalizer version when a rule changes a hash, a deduplication key or a cache key.
- Route a known source to its structured adapter before generic HTML. A new adapter covers one
  explicitly supported public source.
- A GitHub or social-platform URL belongs to the service that owns the provider. Today the router
  classifies GitHub, X, Instagram and Threads hosts, but the pipeline still fetches such a URL as a
  generic public page. Do not extend that path to private or authenticated content.

### Network policy

- Keep these controls: the scheme, host and port allowlists; DNS answer checks; the block on
  loopback, link-local, private, multicast, metadata-service and other non-global ranges; the check
  of each redirect hop; the timeouts of a request and of the whole operation; the body,
  decompression, connection, redirect and retry limits; and the global and per-host budgets.
- Treat each new DNS answer as unknown. An earlier safe answer authorizes nothing, because the answer
  can be rebound.
- Configure a proxy explicitly, and give the process no ambient access to internal service networks.
- Report a policy block, a DNS failure and a remote HTTP failure as different classes. A public error
  must not name an internal address.
- Test IPv4, IPv6, encoded and alternative address forms, redirects and changed DNS answers.

### HTTP retrieval

- Use the shared connection pool and the one user agent.
- Stream a large body and hash it as it arrives. Enforce a limit before the allocation when possible.
- Honour `Retry-After`, `ETag` and `Last-Modified` where they are semantically valid.
- Record the final URL, status, MIME evidence, the headers that provenance needs, byte counts and
  timings. Never record an authorization header, a cookie or a secret query value.
- A MIME type that the server declares is evidence. Sniff the content within a bounded prefix.
- Detect error pages and anti-bot responses, and report them as such rather than as articles.
- Retry only an eligible transient failure. Do not retry a policy block, a deterministic parser
  failure, an unsupported format or a confirmed permanent HTTP response.
- Do not race frameworks that each repeat DNS, HTTP, parsing or browser startup. A hedged request is
  an exception: it needs measured latency evidence, a bounded delay, a cheap idempotent operation and
  accounting for cancellation. Browser work and paid remote extraction are not default candidates.

## Parsing and quality

### Parsers

- Use a standards-compliant parser, because real input is malformed.
- Keep a reference to the raw bytes, so that a newer parser can process the document again.
- Do not render active HTML in the extractor process. Sanitize where output is rendered.
- Bound parser depth, node count, table size, image count and known pathological input.
- Run CPU-heavy parsing and compression on a bounded blocking pool, not on an async worker.
- For a PDF, keep page and provenance information where it exists, and bound the file size, the object
  count and decompression. OCR is not part of the default path.

### Candidates

- A candidate is narrow and deterministic. It returns structured content, evidence and diagnostics,
  and it never fetches. Semantic, readability and density candidates exist. Publisher selectors and
  sufficiently complete JSON-LD article bodies are possible later ones.
- Put a host rule in an explicit adapter or strategy configuration with a fixture, not in the common
  core.

### Quality scoring

- Accept content on an explainable deterministic score, never because text is not empty or because
  one strategy finished first.
- Useful signals: text volume and paragraph distribution; text-to-DOM ratio; link and boilerplate
  density; agreement of the title, metadata and body; duplicate blocks; navigation, footer and
  related-content share; error, paywall, consent and challenge markers; sentence structure;
  suspicious truncation; metadata completeness.
- Store the selected candidate, the component scores and the escalation reason. Store the thresholds
  or the evaluator version that fixes them; today it is the version (`quality_v1`).
- Change a threshold only with an evaluation on the golden corpus. Do not tune it for one failing
  site when that lowers quality elsewhere.

## Document IR

- Keep the block order and use the typed block variants of the contract. Today these are heading and
  paragraph. A new kind follows ADR-0010 in `ratatoskr-contracts`, because a reader rejects a kind it
  does not know. Lists, quotes, code, tables and images are the intended next kinds.
- Attach provenance to each block. Separate metadata that the source declares from metadata that
  normalization inferred.
- Normalize deterministically before you hash, and do not rewrite the meaning of text.
- Keep unknown or extension data only through a documented safe mechanism, or in the raw blob.
- A change to IR serialization or canonical hashing needs a contract changeset with a plan for
  documents that already exist, because it changes every derived `document_id`.
- A published result references the document ID, the original and final URLs, the raw blob and its
  hash, the normalized hash, the IR contract version (the major in the event type), the strategy and
  quality, the provenance, and the result status with a reference to the diagnostics.

## Browser

- Escalation needs deterministic evidence. Valid evidence is an empty JavaScript shell, content that
  appears only after hydration, a known browser-required host, or a low score after a safe direct
  extraction. An authorized session-backed operation needs its own design outside the public path.
- The implemented policy is narrower. All of these must hold: the direct result was rejected on
  quality, `render.enabled` is on, the bytes show an empty shell, `render.allowed_hosts` permits the
  host, and the daily budget has capacity.
- Reuse the browser process, but give each job a fresh context. Remove contexts, storage, downloads
  and temporary files after each job.
- Enforce navigation, total time, CPU, memory, process and network limits. Keep egress and filesystem
  access minimal.
- Block images, fonts, video, ads and trackers that the job does not need.
- Apply an equivalent SSRF policy to every destination the browser requests.
- Return the rendered DOM and network evidence, not an interpreted article. The extractor parses and
  scores that DOM with the same code as a direct fetch.
- Keep one render in flight per extractor process. [`INTERFACES.md`](INTERFACES.md#bus-identity) gives
  the reason.

## Caching and host strategies

`SafeFetcher` can revalidate a prior record, but the pipeline passes none today, so each run fetches.
No host-strategy store exists yet. These rules apply to the code that adds them.

- Build a cache key from the normalized request and every factor that changes the representation.
  Record the parser, normalizer, strategy and IR versions.
- Do not serve a stale entry when the caller asks for revalidation. A `304` must resolve to a prior
  body that was verified.
- A cached or conditional response keeps the content identity and the provenance.
- A host observation may hold the preferred strategy, success and quality rates, latency percentiles,
  the escalation rate, failure classes, and an expiry with a version. It orders the attempts. It never
  turns off a safety check or fixes a host to a failing strategy, so it needs a bounded expiry and a
  fallback.

## Telemetry and evidence

### Telemetry

- Cover fetch, parse and extraction time; bytes downloaded and decompressed; candidate scores and the
  selected strategy; escalation reason and rate; cache results; the class of a policy block; retry
  count and failure class; CPU or blocking-pool time; resource signals; and operation and correlation
  IDs. `README.md` (section Observability) lists the metrics that exist.
- Do not put a host or a URL in a metric label, because the set is unbounded. Use structured logs or
  sampled traces for detail.
- Apply retention and access control to raw blobs, which can hold uploaded private content.

### Corpus and tests

- Evaluate a material extraction change on representative fixtures: static articles; malformed HTML;
  hydration-required pages; Russian, English and French text; long, code-heavy, table and media pages;
  PDFs; error, deletion, paywall, consent and anti-bot pages; SSRF and redirect attacks. The committed
  corpus covers a part of this list, so name the gaps that matter for your change.
- Measure completeness, boilerplate, p50 and p95 latency, outbound requests, browser launches, bytes,
  CPU, memory and cost.
- Property or fuzz tests cover parsers and hostile input. Keep a test which
  proves that the ordinary path starts no browser.
- Use minimized synthetic or permitted fixtures with a stated origin. Do not commit a captured
  personal page, a cookie, a credential or a copyrighted full site.

### Pull requests

- Separate a safety change from a scoring or performance change when possible, so that each can be
  reverted alone.
- Before you add a framework or an extraction provider, state which existing responsibility it
  replaces. Overlapping frameworks are the problem this service was built to remove.
