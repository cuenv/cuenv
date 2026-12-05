#!/usr/bin/env bash
set -euo pipefail
for dir in dist/*/; do
	platform=$(basename "$dir")
	cp "$dir/cuenv" "dist/cuenv-$platform"
done
gh release upload "$TAG" -R cuenv/cuenv dist/cuenv-*
