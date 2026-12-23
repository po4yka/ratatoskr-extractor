# Extractor testing strategy

## Test layers

- URL normalization/classification properties and adversarial SSRF cases.
- Redirect, DNS, timeout, body, decompression, MIME, and cache behavior with local servers.
- DOM candidate determinism, quality scoring, provenance, and IR round trips.
- HTML/PDF fuzzing and malformed fixtures.
- Browser isolation, blocked resources, cancellation, memory/time limits, and no profile leakage.
- Current-schema application, outbox/inbox replay, BlobStore verification, and duplicate commands.
- Golden corpus. It covers HTML, direct PDF, Hacker News, Reddit and YouTube transcripts today;
  multilingual, code/table-heavy, SPA, paywall and error pages remain to be added.

## Regression gates

Track completeness/boilerplate, p50/p95 latency, requests and bytes per URL, CPU, memory, browser escalation, and failure class. A quality or cost regression requires explicit approval and fixture evidence.

Fixtures must be synthetic, licensed, or captured with permission and scrubbed of credentials/personal data.

## Test-first

`AGENTS.md` carries the rule: work on one behaviour at a time, add a failing test, then make it pass.

The loop:

1. Write the test that states the behaviour. Run it. Confirm it fails, and read the failure — a test that
   fails because it does not compile has proved nothing about the behaviour.
2. Write the smallest change that makes it pass. Run it again.
3. Refactor only once it is green, adding no test and changing no behaviour.

One check stands behind this, and it cannot see the order: a step in `.github/workflows/fleet.yml`
fails when this repository holds a manifest and a `ci.yml` that never runs a test.

`ratatoskr-workspace/docs/QUALITY_GATES.md` records why the order itself is not checkable, rather
than leaving the gap to be discovered.
