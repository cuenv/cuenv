#!/usr/bin/env bash
set -euo pipefail

# The store clones a blob into place where the file system can share blocks.
# That is only exercised on btrfs or xfs, which CI runners do not have by
# default, so mount an xfs image on a loop device and run the test there.
if ! command -v mkfs.xfs >/dev/null 2>&1; then
	sudo apt-get update -qq
	sudo apt-get install -y -qq xfsprogs
fi

image="$(mktemp)"
mount_point="$(mktemp -d)"
cleanup() {
	sudo umount "$mount_point" 2>/dev/null || true
	rm -rf "$image" "$mount_point"
}
trap cleanup EXIT

truncate -s 512M "$image"
mkfs.xfs -q -m reflink=1 "$image"
sudo mount -o loop "$image" "$mount_point"
sudo chown "$(id -u):$(id -g)" "$mount_point"

# A runner has no toolchain of its own; the flake's shell has.
run=()
if ! command -v cargo >/dev/null 2>&1; then
	run=(nix develop --accept-flake-config --command)
fi
CUENV_REFLINK_DIR="$mount_point" "${run[@]}" cargo test -p cuenv-cas --lib -- reflink
