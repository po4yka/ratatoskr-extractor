# Service foundation

How the extractor process is configured, observed and stopped. The operator sees all of it; no user does.

## Configuration

- One typed tree is read from built-in defaults and from `RATATOSKR__` environment variables. An unknown key, a wrong type or a value outside its limit is refused before any listener binds.
- The report names the key, the environment variable and the rule. It never contains a supplied value.
- `check-config` validates and exits. Exit codes: 78 for a configuration error, 64 for a usage error, 1 for a runtime error.
- No option turns off URL validation or the SSRF policy.
- Every limit below is finite. Zero is refused wherever it would switch the control off, except `fetch.per_host_min_interval_ms`, where 0 means no pacing.

| Area | Defaults |
|---|---|
| `admin.bind` | `127.0.0.1:9088`, port must not be 0; the shipped example binds the same address |
| `blobs.root` | no default, must be set and absolute |
| `database` | `max_connections` 10 (1 to 100), `acquire_timeout_ms` 5000 |
| `bus` | `url` `nats://127.0.0.1:4222` without credentials in it, `poll_interval_ms` 100, `outbox_batch_size` 32 (1 to 1000), `worker_lease_seconds` 60 (1 to 3600, more than the total fetch timeout) |
| `parser` | 50 MiB of input, 250000 DOM nodes |
| `providers` | 8 MiB of input, 2000 blocks |
| `shutdown.grace_seconds` | 25 |

The limits of one subject are in its own file: `safe-fetch.md`, `pdf-extraction.md`, `render-pipeline.md`, `youtube-transcripts.md`, `bus-identity.md`, `outbox-failure-classes.md`.

Tests: `crates/core/tests/config.rs`, `services/extractor/tests/boot.rs`.

## Operator listener

- `/health/live`, `/health/ready`, `/metrics` and `/version` are served on the separate admin listener. Every answer has `Cache-Control: no-store`.
- Liveness depends only on the running process.
- Readiness needs four things: startup is complete, the database answers, NATS is connected, and the outbox publisher is healthy. It is 503 before startup completes and again as soon as shutdown starts.

Tests: `services/extractor/tests/admin.rs`.

## Telemetry

- One process-wide pipeline: JSON or pretty logs, Prometheus metrics, optional OTLP traces.
- Only a closed set of structured fields is written. Telemetry never holds a raw URL, a URL query, a header, a response body, a filesystem path, a credential or free text from a remote error.
- Fetch failures have the bounded classes `policy_denied`, `dns`, `transport`, `timeout`, `resource_limit`, `cache_integrity` and `artifact`.
- Planned: the fetch path does not record these classes yet, so `ratatoskr_extractor_fetch_failures_total` stays empty in a running service.

Tests: `crates/telemetry/tests/redaction.rs`.

## Failures

Configuration, URL, policy, DNS, transport, timeout, resource-limit, cache and artifact failures are separate typed errors. An expected failure is never a panic, and no caller has to match error text. A URL that resolves to a prohibited address is a policy denial, not a DNS or transport error.

## Shutdown

1. The process becomes not ready.
2. It admits no new work.
3. Admitted work may finish within `shutdown.grace_seconds`.
4. The remaining work is cancelled, and every owned task is joined before exit.

When one of the background loops stops by itself, the process ends with an error so that its supervisor restarts it.

Tests: `services/extractor/tests/shutdown.rs`.
