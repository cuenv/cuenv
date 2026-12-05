#!/usr/bin/env bash
set -euo pipefail
task_root="$PWD"
source_root="$task_root/.cuenv-source"
mkdir -p .cuenv-cache .cuenv-tmp .git/refs .git/objects "$source_root"
trap 'rm -rf "$task_root/.cuenv-cache" "$task_root/.cuenv-tmp" "$source_root"' EXIT
export XDG_CACHE_HOME="$PWD/.cuenv-cache"
export CUE_CACHE_DIR="$PWD/.cuenv-cache/cue"
export TMPDIR="$PWD/.cuenv-tmp"
export TMP="$TMPDIR"
export TEMP="$TMPDIR"
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL=/dev/null

TAG=${TAG:-$(git describe --tags --abbrev=0 2>/dev/null || echo "")}
if [ -z "$TAG" ]; then
	echo "Error: No git tag found"
	exit 1
fi

# Recreate the complete checked-out commit, including tracked
# symlinks and contrib packages, then give CUE its clean tree.
git archive --format=tar HEAD | tar -x -C "$source_root"
git -C "$source_root" init --quiet
git -C "$source_root" add --force -A
git -C "$source_root" -c user.name=cuenv -c user.email=cuenv@localhost commit --quiet -m "CUE release source"
cd "$source_root"
cue mod publish "v$TAG"
