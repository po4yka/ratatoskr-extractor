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
- Chromium starts once per process, with its own sandbox on. Each job has a fresh browser context, which is closed however the job ends, `total_timeout` included. When Chromium does not close it within 5 seconds, the worker ends Chromium.
- Without a working Chromium the worker exits with an error after the job that found out. The other jobs stay on the queue for the next process.
- Image, font and media requests are denied and counted.
- Connections for a WebSocket and downloads are denied and counted with them.
- Chromium opens the URL of the command as it is. It does not turn `http` into `https`.
- The page gets one navigation and 750 ms to settle. Navigation time, total time and DOM size are limited by the command. A DOM above the limit is `size_limit`, and no bytes are stored. The same class ends a job that receives more than 64 MiB.
- A page that cannot be loaded is `navigation_failed`. An address that answers with a download never loads and ends as `navigation_timeout`.
- The DOM is stored as `text/html` under the owner `ratatoskr-browser-worker`.
- A stored page is removed 1 hour after it was stored for the last time. The worker looks at its start and every 10 minutes, between two jobs. Only the run that asked for the page reads it, at once, and waits at most 45 seconds. The same page rendered again gets a new hour. The start also removes what an ended process had written of a page.
- So a document that a user removes leaves its rendered page for at most about 1 hour and 10 minutes while the worker runs. The extractor cannot erase it: the store belongs to the worker.

Tests: `services/browser-worker/tests/renderer.rs`, `services/browser-worker/tests/egress.rs`, `services/browser-worker/tests/transport.rs`, `crates/blob-store/tests/age.rs`.

## Network of a page

- A filtering proxy inside the worker is the only way from a page to a network. It listens on a random port of `127.0.0.1`. Chromium sends everything to it, loopback destinations included, and resolves no name itself.
- For each connection the proxy applies the scheme and port rules of `safe-url-routing.md`, resolves the name once, checks every address of the answer, and connects to exactly those addresses. A DNS answer that changes later has no effect.
- So it does not matter what asks: the page, a redirect, a frame, a popup, a worker, a WebSocket or a preconnect. No connection is made to a forbidden destination, and each attempt is counted with the blocked requests.
- The job is `policy_blocked`, with no completion event, when that destination is the target, a redirect of it, or the page that the main frame ends on. A loaded page that asks for a forbidden destination beside that is a result: it holds nothing from there. A name that does not resolve fails only its own request.
- A tunnel is carried when its first message is a TLS `ClientHello` that offers HTTP/2. Chromium offers it for pages and resources and never for a connection that it opens for a WebSocket. Every other tunnel is closed before its destination is contacted, and counted.
- The proxy serves while a job runs. The end of the job closes all its connections.
- WebRTC may use no UDP outside a proxy, and QUIC is off. WebTransport does not work behind a proxy.
- The traffic of Chromium itself goes to a port that serves nothing.
- A server that supports WebSockets inside HTTP/2 (RFC 8441) can get one in a connection that Chromium already has to it. The proxy cannot see that. Such a WebSocket reaches only that server, whose address was checked, counts toward the 64 MiB, and ends with the job.
- Limits of this barrier: it holds as long as Chromium keeps to its proxy setting. A page that takes over the browser process can open its own connections. The kernel rules of the next section are for that case.

Tests: `services/browser-worker/tests/egress.rs`, `services/browser-worker/src/egress/tests.rs`, `services/browser-worker/src/client_hello.rs`.

## Service unit and kernel rules

`deploy/systemd/ratatoskr-browser-worker.service` runs the worker as its own user, `ratatoskr-browser-worker`. `deploy/nftables/ratatoskr-browser-worker.nft` says what that user may connect to, whichever process of it asks. The unit loads the rules as root before each start, and does not start without them.

| Destination of the user | Rule |
|---|---|
| port 53, any address | allowed: the resolver can be on loopback or in the home network |
| `127.0.0.1:4222` | allowed: the broker |
| `127.0.0.1`, ports 32768 to 60999 | allowed: the proxy and the control connection of Chromium get random ports from there |
| every other loopback port, and every address of the host itself | refused |
| private, link-local, shared (`100.64.0.0/10`), reserved and multicast addresses | refused |
| IPv6 | refused, and the unit has no IPv6 sockets |
| other addresses, TCP ports 80 and 443 | allowed |
| everything else | refused |

- The two barriers have different tasks. The proxy knows the job, the name and the protocol, and holds against a page. The kernel knows only the user, the address and the port, and holds against a process that ignores the proxy.
- The broker and a forbidden service can both be on `127.0.0.1`, so the kernel rule is about ports. `IPAddressDeny=` of systemd has no ports, and does nothing without a word when the kernel cannot do it.
- A computer of the home network can have a public IPv6 address, which no rule can tell from the internet. That is why the worker has no IPv6. A site with only IPv6 addresses cannot be rendered.
- What stays open to a page that takes over Chromium: the resolver, any service that listens on `127.0.0.1` in the random range, and the login of the broker with the narrow rights of the worker.
- `nft flush ruleset` and a reload of `nftables.service` remove the rules until the worker starts again. A stop or a restart of `nftables.service` does the same to the worker.

The unit has the hardening of the extractor, except for what the sandbox and the JavaScript engine of Chromium need:

| Setting | Reason |
|---|---|
| no `MemoryDenyWriteExecute=` | the engine compiles to memory that it runs |
| `RestrictNamespaces=user pid net` | Chromium locks up its renderers in these kinds of namespaces |
| `SystemCallFilter=` with `chroot` | a renderer loses the file system with it |
| `HOME` and the XDG directories in the private `/tmp` | Chromium writes there |

`NoNewPrivileges=yes` stays, because this sandbox needs no setuid helper. The kernel must allow unprivileged user namespaces, as Debian does. `--no-sandbox` is never the answer to a failed start.

On SIGTERM the worker ends the render in progress and exits with success. The log has one line for each render, with its id and its result and without its URL.

Tests: `tools/check-browser-unit.sh`, which CI runs on `linux/arm64` with Debian 13 and its Chromium.

## Recycling

- After `BROWSER_MAX_JOBS_PER_PROCESS` jobs (500) the worker stops pulling and exits with success, so that its supervisor starts a fresh Chromium. The limit is always finite.
- A completed job and a failed job each count once. A repeated command that needs no render does not count.

Tests: `services/browser-worker/tests/transport.rs`, `services/browser-worker/tests/settings.rs`.
