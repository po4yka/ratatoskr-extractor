# The host in small: Debian 13 with systemd, nftables and the Chromium package of Debian.
# tools/check-browser-unit.sh installs the unit and the binary there and renders a page.
FROM nats:2.15.4-alpine@sha256:fa092d225d8f01cf6a2e8dd0cb51f2dc9457a4cabc47996c18eb1c0bd79aa523 AS nats

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates chromium iproute2 nftables procps python3 systemd systemd-sysv \
 && rm -rf /var/lib/apt/lists/*
COPY --from=nats /usr/local/bin/nats-server /usr/local/bin/nats-server
CMD ["/sbin/init"]
