#!/usr/bin/env bash
set -euo pipefail

bash scripts/flake-drv-paths.sh target/flake-drv-paths/checkout.txt
if ! diff -u target/flake-drv-paths/checkout.txt target/flake-drv-paths/exec-root.txt; then
  echo "The flake evaluates differently in a task exec root than in the checkout." >&2
  echo "Either the flake reads a file nix/source-files.json does not list, or the" >&2
  echo "exec root picked up untracked or ignored files under a listed tree" >&2
  echo "(see git status --ignored); input globs do not consult .gitignore." >&2
  exit 1
fi
echo "Exec-root and checkout evaluations match."
