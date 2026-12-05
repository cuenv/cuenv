#!/usr/bin/env bash
set -euo pipefail

audit_db="$(mktemp -d "${TMPDIR:-/tmp}/cuenv-audit-db.XXXXXX")"
trap 'rm -rf "$audit_db"' EXIT

git clone --quiet https://github.com/RustSec/advisory-db.git "$audit_db"
find "$audit_db" -name '*.md' -exec sed -E -i.bak '/^cvss = "CVSS:4\.0\//d' {} +
find "$audit_db" -name '*.bak' -delete

# The yanked check reads the crates.io index cache that
# `--no-fetch` never fills. A runner without a warm cache
# (a cold Namespace volume) reports every crate as "not in the
# index" and fails whatever the advisories say, so fill it.
cargo fetch --locked

# Ignores live in .cargo/audit.toml, shared with the pinned
# `checks.audit` flake check.
cargo audit --db "$audit_db" --no-fetch --deny warnings
