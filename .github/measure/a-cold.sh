#!/usr/bin/env bash
# A cold: a fresh chroot store that sees only cache.nixos.org, so crane's
# dependency derivations and the checks are built from scratch.
cd "$GITHUB_WORKSPACE"; source .github/measure/lib.sh
echo "| step | time | rc |" >> "$GITHUB_STEP_SUMMARY"; echo "|---|---|---|" >> "$GITHUB_STEP_SUMMARY"
STORE="local?root=/tmp/coldstore"
cold() {
  nix build ".#checks.x86_64-linux.$1" -L --accept-flake-config --no-link \
    --store "$STORE" --option substituters https://cache.nixos.org \
    --option extra-substituters "" --option trusted-public-keys cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=
}
t A_cold_fmt cold cuenv-fmt
t A_cold_clippy cold cuenv-clippy
t A_cold_nextest cold cuenv-nextest
t A_cold_clippy_again cold cuenv-clippy
touch_core
t A_cold_edit_clippy cold cuenv-clippy
