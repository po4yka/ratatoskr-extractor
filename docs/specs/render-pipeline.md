# Browser rendering

When the extractor asks for a rendered page, and how the separate browser worker renders it. `docs/specs/browser-rendering.md` of `ratatoskr-workspace` holds the contract between the two.

## Job messages

- `crates/render-job` defines the command `cmd.content.render.requested.v1` and the events `evt.content.render.completed.v1` and `evt.content.render.failed.v1`.
- The command refuses unknown fields, so a cookie, a token or a storage state cannot be sent.
- A completion names the rendered DOM as a `BlobRef` owned by the worker, with a summary of the network traffic. No DOM bytes travel on the bus.
- Failure classes: `policy_blocked`, `navigation_timeout`, `total_timeout`, `size_limit`, `navigation_failed`, `browser_unavailable`.
- Committed bytes pin the JSON shapes.

Tests: `crates/render-job/tests/schema.rs`.

## Escalation

A render is considered only when a direct HTML extraction ends in a quality rejection. All gates must pass, in this order; the first that fails is the denial reason.

| Gate | Denial reason |
|---|---|
| the page was rejected for quality | `quality_not_rejected` |
| `render.enabled` is on (off by default) | `rendering_disabled` |
| the raw bytes look like an empty shell (`id="root"`, `id="app"` or `__NEXT_DATA__`) and every candidate has under 120 bytes of text | `not_an_empty_shell` |
| the final host is in `render.allowed_hosts` | `host_not_allowed` |
| the budget of the UTC day has a unit left | `daily_budget_exhausted` |

- An empty `render.allowed_hosts` allows every host. An entry matches the whole host name, so subdomains need their own entries. Write entries in lowercase: the host is lowercased, the entry is not.
- `render.max_escalations_per_day` is 500. Concurrent runs cannot exceed it: with one unit left, one run gets it and the other is denied.
- A denial publishes no command, spends no unit, is stored on the run as a `render_policy` step, and leaves the run failed as `quality`.
- An approval spends one unit, then publishes exactly one command. The unit stays spent when the publish fails.
- One extractor process has at most one render in flight. A second run waits for its turn before its command is published, after its unit of the day budget is spent. `docs/INTERFACES.md` gives the reason.
- A cancelled run does not stop its render. The turn passes on after the answer or the deadline of that render.
- From its own publish on, the extractor waits at most the render budget.
- Returned DOM is verified in the worker's store (`render.worker_blobs_root`) and goes, read as UTF-8, through the same parser, candidates, evaluator and events as fetched HTML. Provenance names the rendered artifact. A second quality rejection ends the run; there is no second render.
- A worker failure ends the run with the worker's class. No answer in time is `navigation_timeout`.

Limits: `render.navigation_timeout_ms` 15000, `render.total_timeout_ms` 45000, 8 MiB of DOM.

Tests: `services/extractor/tests/render_escalation.rs`, `crates/eventing/tests/render_budget.rs`, `crates/eventing/tests/authorized_bus.rs`.

## Worker

- Commands arrive at least once. `render_id` is remembered in a key-value bucket for 24 hours, so a repeated command is acknowledged without a render.
- The order is: publish the outcome, mark the id done, acknowledge. A storage or bus failure leaves the command unacknowledged. A malformed command is acknowledged and skipped.
- Chromium starts once per process. Each job has a fresh browser context, which is closed however the job ends.
- The target, every redirect and every other HTTP request of the page pass the policy of `safe-url-routing.md` first. One violation fails the job as `policy_blocked`, with no completion event. A loopback target is refused in the deployed binary too.
- Image, font and media requests are denied and counted.
- Planned: denial of WebSocket connections and downloads. The worker neither blocks nor counts them today, and the address policy does not see a WebSocket connection.
- The page gets one navigation and 750 ms to settle. Navigation time, total time and DOM size are limited by the command. A DOM above the limit is `size_limit`, and no bytes are stored.
- Planned: `navigation_failed`. The worker does not report it; a navigation error leads to the DOM that Chromium shows.
- The DOM is stored as `text/html` under the owner `ratatoskr-browser-worker`.

Tests: `services/browser-worker/tests/renderer.rs`, `services/browser-worker/tests/transport.rs`.

## Recycling

- After `BROWSER_MAX_JOBS_PER_PROCESS` jobs (500) the worker stops pulling and exits with success, so that its supervisor starts a fresh Chromium. The limit is always finite.
- A completed job and a failed job each count once. A repeated command that needs no render does not count.

Tests: `services/browser-worker/tests/transport.rs`, `services/browser-worker/tests/settings.rs`.
