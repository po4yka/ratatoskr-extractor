# Deploy Ratatoskr Extractor

The extractor is one `systemd` process. Raw artifacts stay in its private content-addressed tree;
there is no blob HTTP service.

```bash
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin ratatoskr-extractor
# /etc/ratatoskr and the log directory belong to the shared `ratatoskr` group, exactly as
# ratatoskr-platform's deploy/README.md step 1 creates them; the unit names that group in
# SupplementaryGroups=. A per-service owner here would lock every other service out of both.
sudo getent group ratatoskr >/dev/null || sudo groupadd --system ratatoskr
sudo install -d -m 0750 -o root -g ratatoskr /etc/ratatoskr
sudo install -d -m 0700 -o ratatoskr-extractor -g ratatoskr-extractor \
  /mnt/nvme/ratatoskr/blobs/ratatoskr-extractor
sudo install -d -m 0770 -o root -g ratatoskr /mnt/nvme/ratatoskr/logs
# PostgreSQL is the `shared-postgres` container; there is no postgres user on the host.
docker exec -i shared-postgres psql -U postgres -d postgres -v ON_ERROR_STOP=1 < deploy/postgres/role.sql
# Set the database password outside Git, then install the private seed whose public key replaces
# the EXTRACTOR placeholder in the host NATS authorization file (see "Bus identity" below):
sudo install -m 0640 -o root -g ratatoskr-extractor /path/to/extractor.nkey \
  /etc/ratatoskr/extractor.nkey
# Telegram blob captures: the group that may read the Telegram service's blob root.
sudo getent group ratatoskr-telegram-blobs >/dev/null || sudo groupadd --system ratatoskr-telegram-blobs
sudo install -d -o ratatoskr-telegram-webhook -g ratatoskr-telegram-blobs -m 2750 \
  /mnt/nvme/ratatoskr/blobs/ratatoskr-telegram
# Uploaded files: the group that may read Platform's blob root. The unit needs the group on every
# host. The directory belongs to Platform and is needed only where Platform receives files.
sudo getent group ratatoskr-platform-blobs >/dev/null || sudo groupadd --system ratatoskr-platform-blobs
# The binary of a commit on main is published, after the gate and the arm64 smoke test, as
# ghcr.io/po4yka/ratatoskr-extractor:sha-<commit> with SHA256SUMS and a provenance attestation;
# ratatoskr-workspace's deploy/ansible playbook installs exactly that. By hand, verify it on a machine
# with `oras` and `gh`, copy `out/ratatoskr-extractor` over, and never build on the host:
#   oras pull "ghcr.io/po4yka/ratatoskr-extractor:sha-$COMMIT" -o out
#   gh attestation verify "oci://ghcr.io/po4yka/ratatoskr-extractor:sha-$COMMIT" \
#     --repo po4yka/ratatoskr-extractor --source-digest "$COMMIT" \
#     --signer-workflow po4yka/ratatoskr-workspace/.github/workflows/reusable-release-artifact.yml
#   (cd out && sha256sum -c SHA256SUMS)
# The fallback is the same export stage built locally:
#   docker buildx build --platform linux/arm64 --target export --output type=local,dest=out .
sudo install -o root -g root -m 0755 out/ratatoskr-extractor /usr/local/bin/ratatoskr-extractor
sudo install -m 0640 -o root -g ratatoskr-extractor \
  deploy/systemd/extractor.conf.example /etc/ratatoskr/extractor.conf
sudo install -m 0644 deploy/systemd/ratatoskr-extractor.service /etc/systemd/system/
sudo systemctl daemon-reload
# The unit is WantedBy= and PartOf=ratatoskr.target, which ratatoskr-platform installs and enables
# (its deploy/README.md). Without that target the unit starts now but not at boot.
sudo systemctl enable --now ratatoskr-extractor
```

Verify the unit and the isolated admin plane:

```bash
systemd-analyze verify deploy/systemd/ratatoskr-extractor.service
sudo systemd-run --quiet --wait --pipe --collect --uid=ratatoskr-extractor \
  --property=EnvironmentFile=/etc/ratatoskr/extractor.conf \
  /usr/local/bin/ratatoskr-extractor check-config
curl --fail http://127.0.0.1:9088/health/ready
curl --fail http://127.0.0.1:9088/metrics
sudo systemctl show ratatoskr-extractor -p MemoryHigh -p MemoryMax -p CPUQuotaPerSecUSec -p TasksMax
```

Readiness requires the extractor-owned PostgreSQL schema, a connected JetStream client, and the two
fixed durables Edge provisions (see "Bus identity"). The process consumes
`cmd.content.capture.requested.v1` and `cmd.platform.operation.cancel_requested.v1`, publishes `evt.content.document.extracted.v1` and
`evt.platform.operation.reported.v1`, and publishes `cmd.content.render.requested.v1` when browser
escalation is enabled. Raw and Document IR bytes remain under the private blob root; PostgreSQL and
NATS carry `BlobRef` values only.

## Bus identity

The extractor authenticates with its own nkey and never creates topology. The authoritative
permissions are the `EXTRACTOR` and `EXTRACTOR_BROWSER_WORKER` stanzas of
`ratatoskr-platform/deploy/nats/ratatoskr.conf`; `deploy/nats/identity.conf` and
`deploy/nats/identity-browser-worker.conf` are byte-for-byte copies of those stanzas (comments,
whitespace and the nkey token aside) used by the authorized-broker tests, and a workspace check fails
when a copy diverges. Replace only the public-nkey placeholder in the host file; seeds stay in
`/etc/ratatoskr/extractor.nkey` and `/etc/ratatoskr/extractor-browser-worker.nkey`.

Each stanza lets its identity subscribe to one inbox prefix and nothing else: `_INBOX_extractor.>`
for the extractor and `_INBOX_extractor_browser_worker.>` for the worker. Every connection the
processes open sets that prefix, because a JetStream reply is delivered to the subscription that
matches the reply subject, and a shared `_INBOX.>` grant would let a compromised service read
another service's deliveries. A build from before this change cannot complete JetStream requests
under the new stanzas (the reply is never delivered and the call times out), so reload NATS and
deploy the services of one snapshot together.

Start order on a fresh broker: reload NATS with the new authorization, start `ratatoskr-edge`, then
start the extractor and the browser worker. Edge creates the `ratatoskr_commands` and
`ratatoskr_events` streams, the `ratatoskr_extractor_capture`, `ratatoskr_extractor_operation_cancels`
and `ratatoskr_browser_worker` command durables, the `ratatoskr_extractor_render_awaits` event durable and the
`browser_worker_completions` bucket. Until Edge has done so, the extractor runs but is
not ready: `/health/ready` and the log name the missing durable, and it becomes ready without a
restart. `RATATOSKR__BUS__PROVISION_TOPOLOGY=true` (and `BROWSER_PROVISION_TOPOLOGY=true` for the
worker) lets a process create the topology itself; it exists for an unauthenticated development
broker and is refused together with an nkey seed. A publish refused by the broker never reaches the
client as an error: it appears as a missing acknowledgement, so check the NATS server log for a
`Publish Violation`.

## Browser worker

The worker is a separate process with its own identity and configuration. `deploy/systemd/browser-
worker.conf.example` is its `EnvironmentFile`: `BROWSER_NATS_URL`, `BROWSER_NKEY_SEED_PATH`,
`BROWSER_BLOBS_ROOT`, `BROWSER_DURABLE_NAME`, `BROWSER_COMPLETIONS_BUCKET` and
`BROWSER_MAX_JOBS_PER_PROCESS`, and a test loads it through the worker's own settings, so a key the
worker does not know fails the build. It sets no `BROWSER_PROVISION_TOPOLOGY`: Edge provisions the
`ratatoskr_browser_worker` durable and the `browser_worker_completions` bucket first, and the worker
refuses to run until they exist. The `browser` profile of `compose.yaml` is for development against
an unauthenticated broker only.

The worker needs Debian's Chromium and nftables. Do not add `--no-sandbox` anywhere. `docs/specs/
render-pipeline.md` (section "Service unit and kernel rules") explains the unit.

```bash
sudo apt-get install -y chromium nftables
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin ratatoskr-browser-worker
# The group of the directory is the extractor's, which reads the rendered pages. setgid passes it on.
sudo install -d -m 2750 -o ratatoskr-browser-worker -g ratatoskr-extractor \
  /mnt/nvme/ratatoskr/blobs/ratatoskr-extractor-browser-worker
sudo install -m 0640 -o root -g ratatoskr-browser-worker /path/to/extractor-browser-worker.nkey \
  /etc/ratatoskr/extractor-browser-worker.nkey
sudo install -m 0755 out/ratatoskr-browser-worker /usr/local/bin/ratatoskr-browser-worker
sudo install -m 0640 -o root -g ratatoskr-browser-worker \
  deploy/systemd/browser-worker.conf.example /etc/ratatoskr/browser-worker.conf
sudo install -m 0644 deploy/nftables/ratatoskr-browser-worker.nft /etc/ratatoskr/browser-worker.nft
sudo install -m 0644 deploy/systemd/ratatoskr-browser-worker.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now ratatoskr-browser-worker
```

The extractor sends no job before `RATATOSKR__RENDER__ENABLED=true` in `extractor.conf`, with
`RATATOSKR__RENDER__WORKER_BLOBS_ROOT` as in the example.

### Check Chromium on the host

The kernel of the Raspberry Pi 5 has pages of 16 KiB, which CI does not have. Chromium before 134
crashed on it, some of the time only after half a minute. Run this after the unit has started once, so
that the kernel rules are in place, before you turn rendering on:

```bash
getconf PAGESIZE; apt-cache policy chromium | head -3; tail -n 1 /mnt/nvme/ratatoskr/logs/browser-worker.log
for run in 1 2 3 4 5; do
  sudo systemd-run --quiet --wait --pipe --collect --uid=ratatoskr-browser-worker \
    --property=PrivateTmp=yes --property=NoNewPrivileges=yes --property=MemoryMax=1536M \
    --property="RestrictNamespaces=user pid net" --property="SystemCallFilter=@system-service chroot" \
    --property=SystemCallErrorNumber=EPERM --setenv=HOME=/tmp \
    /usr/bin/timeout 60 /usr/lib/chromium/chromium --headless --user-data-dir=/tmp/check \
    --no-first-run --disable-gpu --dump-dom https://quotes.toscrape.com/js/ 2>/dev/null \
    | grep -o 'class="quote"' | wc -l
done
```

Good: `16384`, version 134 or later, a log line with `the worker waits for render jobs`, and `10` five
times. The ten quotes exist only after JavaScript has run. A `0` is a crash, or no network: run the
command without `2>/dev/null` and read the message. These runs are short, and a crash can
need half a minute, so also read `render_failed` and the restarts of the unit during the first days
(`systemctl show -p NRestarts ratatoskr-browser-worker`). If Chromium crashes, leave rendering off; the
4 KiB kernel of the Raspberry Pi is the fallback.

## Feed reader

Platform reads feeds through `POST /internal/feeds/read` (`docs/specs/feed-reader.md`). The listener
is off until `RATATOSKR__API__FEED_READER_SERVICE_SECRET` is set in `/etc/ratatoskr/extractor.conf`;
Platform holds the same value. Make it with `openssl rand -hex 32` and keep it out of Git. The port is
`RATATOSKR__API__BIND`, by default `127.0.0.1:8102`. Never publish it: whoever holds the secret can
make the host send requests to public addresses, and can remove the documents of a user whose id is
known: Platform removes documents over the same listener (`docs/specs/library-removal.md`).

## Outbox delivery and readiness

A fact row is published, retried forever with backoff, or undeliverable (see "Outbox delivery" in
`README.md`). Only a message larger than the broker accepts is undeliverable: the NATS limit is 8 MiB
(`max_payload` in `ratatoskr-platform/deploy/nats/ratatoskr.conf`), and the extractor stops enqueueing
a document event above `RATATOSKR__BUS__MAX_EVENT_BYTES` (default 8000000). A broker outage of any
length loses nothing. Watch the gauge `ratatoskr_extractor_outbox_undeliverable`: each of these messages is
lost work that only a person can repair, and readiness does not show it.

`/health/ready` turns 503 with `outbox: publish_failed` when the publisher is refused repeatedly: the
oldest unpublished row has failed three times, or has failed and is older than 300 seconds. Read the
gauge `ratatoskr_extractor_outbox_pending` and the oldest row in `extractor.outbox`. A refused publish
shows only as a missing acknowledgement, so check the NATS server log for a `Publish Violation`; fixing the ACL is
enough, the relay needs no restart.

## Blob captures

A capture whose payload names a blob reads the bytes from the blob root of the service that stored them:

| Service | Setting | Group |
|---|---|---|
| Telegram | `RATATOSKR__BLOBS__TELEGRAM_ROOT`, default `/mnt/nvme/ratatoskr/blobs/ratatoskr-telegram` | `ratatoskr-telegram-blobs` |
| Platform | `RATATOSKR__BLOBS__PLATFORM_ROOT`, default `/mnt/nvme/ratatoskr/blobs/ratatoskr-platform` | `ratatoskr-platform-blobs` |

The unit reads them through `SupplementaryGroups=` and `ReadOnlyPaths=`; the extractor never writes,
renames or deletes there. Each directory is created setgid (`install -d -m 2750 -g <group>`) so that new
files inherit the group. When the group may not read a file, the run fails with `blob_unreadable`.

**Create both groups before you install the unit.** systemd does not start a unit whose supplementary
group does not exist; `systemctl status` shows `216/GROUP`. The Platform directory may be absent: the
service starts, and only a capture that names it fails, with `blob_missing`. When the directory is
created later, no restart is necessary.

The unit intentionally does not use `IPAddressDeny=any`: public HTTP egress is the extractor's job.
The resolver and every redirect hop enforce the SSRF policy. Host firewall policy remains a separate
deployment check. The unit has no IPv6 sockets, so the host needs a name server with an IPv4
address in `/etc/resolv.conf`; the local stub of systemd-resolved is one.
