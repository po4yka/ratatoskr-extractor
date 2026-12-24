# Bus identity

What the extractor and the browser worker may do on NATS, and who creates the topology.

## Topology

- `ratatoskr-edge` creates the streams, the durables and the bucket. The extractor creates them only with `bus.provision_topology`, which is off by default, is for a development broker, and is refused together with an nkey seed.
- Without provisioning, the capture durable has the fixed name `ratatoskr_extractor_capture`. Another name is accepted only with provisioning.
- When a durable is missing or differs from the table, the extractor is not ready. The log names the durable, and `/health/ready` names it too. The extractor keeps running, looks again after 1 to 30 seconds, and becomes ready without a restart. It never creates or changes a durable.
- The extractor also starts while the bus is down. It tries to connect again after 1 to 30 seconds, and reads the seed file for each attempt.

| Durable | Filter | Settings |
|---|---|---|
| `ratatoskr_extractor_capture` | `cmd.content.capture.requested.v1` | explicit ack, 30 s ack wait, 12 deliveries |
| `ratatoskr_extractor_operation_cancels` | `cmd.platform.operation.cancel_requested.v1` | explicit ack, 30 s ack wait, unlimited deliveries |
| `ratatoskr_extractor_render_awaits` | `evt.content.render.>` | no ack, new messages only |
| `ratatoskr_browser_worker` | `cmd.content.render.requested.v1` | explicit ack, 5 min ack wait, 12 deliveries |

Tests: `crates/core/tests/config.rs`, `crates/eventing/tests/authorized_bus.rs`, `services/extractor/tests/admin.rs`.

## Extractor permissions

- With its own identity the extractor can read its capture and cancel durables, publish the document fact and the operation report with acknowledgement, publish render commands and read render results.
- It cannot publish `evt.social.source.captured.v1` and cannot read another service's durable.
- `deploy/nats/identity.conf` equals the `EXTRACTOR` stanza of the host configuration. It has no `evt.>` and no `$JS.API.>` grant.

## Inbox prefix

- Every connection sets its own reply prefix: `_INBOX_extractor` for the extractor and `_INBOX_extractor_browser_worker` for the worker.
- Each identity may subscribe to exactly `<prefix>.>` and nothing else. A shared `_INBOX.>` grant would let one service read another service's deliveries.

Tests: `crates/eventing/tests/identity_fragment.rs`, `services/browser-worker/tests/identity_fragment.rs`.

## Browser worker

- It connects with an nkey when `BROWSER_NKEY_SEED_PATH` is set.
- It looks up its durable and the `browser_worker_completions` bucket, and refuses to run when one is missing. It creates them only with `BROWSER_PROVISION_TOPOLOGY`, which is refused together with a seed.
- Its identity cannot create a stream and cannot publish `evt.platform.operation.reported.v1`.

Tests: `services/browser-worker/tests/authorized_bus.rs`, `services/browser-worker/tests/settings.rs`, `services/browser-worker/tests/deployment_profile.rs`.
