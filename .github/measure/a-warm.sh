#!/usr/bin/env bash
# A: Nix check derivations on the shared warm /nix volume plus Cachix.
cd "$GITHUB_WORKSPACE"; source .github/measure/lib.sh
echo "| step | time | rc |" >> "$GITHUB_STEP_SUMMARY"; echo "|---|---|---|" >> "$GITHUB_STEP_SUMMARY"
t eval_clippy nix eval ".#checks.x86_64-linux.cuenv-clippy.drvPath" --accept-flake-config
# First build on this runner: store state is whatever the volume and Cachix hold.
for c in cuenv-fmt cuenv-clippy cuenv-nextest; do t "A_first_$c" build_check $c; done
t A_first_cuenv_pkg build_pkg
# Same inputs again: no-op.
for c in cuenv-fmt cuenv-clippy cuenv-nextest; do t "A_noop_$c" build_check $c; done
t A_noop_cuenv_pkg build_pkg
# One crate changed: crane's dependency derivation is reused.
touch_core
for c in cuenv-fmt cuenv-clippy cuenv-nextest; do t "A_edit_$c" build_check $c; done
t A_edit_cuenv_pkg build_pkg
git checkout -- crates/core/src/lib.rs
