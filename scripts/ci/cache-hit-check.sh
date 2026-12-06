#!/usr/bin/env bash
# Fails when running a cached task twice does not hit the second time.
#
# A task under a Nix runtime once got a new cache key on every run, because
# `nix print-dev-env` names a fresh scratch directory in TMPDIR on each
# activation, and nothing noticed: the task simply ran again. This runs
# `ci.cache-probe` twice against an empty cache directory. A hit leaves the one
# action entry the first run recorded; a miss records a second.
set -euo pipefail

cache_dir="$(mktemp -d)"
trap 'rm -rf "$cache_dir"' EXIT
export CUENV_CACHE_DIR="$cache_dir"

cuenv task ci.cache-probe --skip-dependencies > /dev/null
cuenv task ci.cache-probe --skip-dependencies > /dev/null

entries="$(cuenv cache stats | awk '/Action entries:/ { print $3 }')"
if [ "$entries" != "1" ]; then
	echo "cache-hit-check: the second run of ci.cache-probe did not hit the cache" >&2
	echo "cache-hit-check: expected 1 action entry, found ${entries:-none}" >&2
	cuenv cache stats >&2 || true
	exit 1
fi
echo "cache-hit-check: ok (the second run hit the cache)"
