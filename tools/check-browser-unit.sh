#!/usr/bin/env bash
# Runs the browser worker under its real unit in a container with systemd, and renders one page.
#
#   tools/check-browser-unit.sh <directory with ratatoskr-browser-worker>
#
# The container is privileged, because it runs its own systemd, network and firewall.
set -euo pipefail

if [[ "$#" -ne 1 || ! -x "$1/ratatoskr-browser-worker" ]]; then
  printf '%s\n' 'usage: tools/check-browser-unit.sh <directory with ratatoskr-browser-worker>' >&2
  exit 2
fi
binaries=$(cd "$1" && pwd)
repository=$(cd "$(dirname "$0")/.." && pwd)
image="${BROWSER_UNIT_CHECK_IMAGE:-ratatoskr-browser-unit-check}"
if [[ -z "${BROWSER_UNIT_CHECK_IMAGE:-}" ]]; then
  docker build --quiet --tag "$image" --file "$repository/deploy/browser-worker/unit-check.Dockerfile" \
    "$repository/deploy/browser-worker" >/dev/null
fi
container=$(docker run --detach --privileged --cgroupns=private --tmpfs /run --tmpfs /tmp \
  --volume "$binaries:/artifact:ro" --volume "$repository/deploy:/deploy:ro" \
  --volume "$repository/tools:/tools:ro" ${BROWSER_UNIT_CHECK_ARGS:-} "$image")
trap 'docker rm --force "$container" >/dev/null' EXIT
docker exec "$container" python3 -I /tools/check-browser-unit.py
