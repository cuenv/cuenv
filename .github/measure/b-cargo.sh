#!/usr/bin/env bash
# B: Nix only provides the toolchain (dev shell); cargo does the work.
cd "$GITHUB_WORKSPACE"; source .github/measure/lib.sh
echo "| step | time | rc |" >> "$GITHUB_STEP_SUMMARY"; echo "|---|---|---|" >> "$GITHUB_STEP_SUMMARY"
t B_devshell_enter nix develop --accept-flake-config -c true
cat > /tmp/measure/inner.sh <<'INNER'
cd "$GITHUB_WORKSPACE"; source .github/measure/lib.sh
export CI=true RUSTC_WRAPPER="" CARGO_TARGET_DIR=/tmp/bt CARGO_INCREMENTAL=0
FEATS="--workspace --all-features"
fmt()    { cargo fmt --all -- --check; }
clippy() { cargo clippy $FEATS --all-targets -- -D warnings -D clippy::wildcard_imports -D clippy::undocumented_unsafe_blocks -D clippy::needless_for_each; }
export CUENV_EXECUTABLE="$CARGO_TARGET_DIR/ci/cuenv" CUENV_TEST_PWSH="$(command -v pwsh)"
tests()  { cargo nextest run $FEATS --cargo-profile ci; }
binary() { cargo build --release -p cuenv; }
t B_cold_fmt fmt
t B_cold_clippy clippy
t B_cold_nextest tests
t B_cold_release_binary binary
t B_noop_fmt fmt
t B_noop_clippy clippy
t B_noop_nextest tests
t B_noop_release_binary binary
touch_core
t B_edit_fmt fmt
t B_edit_clippy clippy
t B_edit_nextest tests
t B_edit_release_binary binary
git checkout -- crates/core/src/lib.rs
du -sh /tmp/bt | tee /tmp/measure/target_size.txt
# sccache variant: cold target dir, warm sccache (what the dev shell enables by default)
export RUSTC_WRAPPER="$(command -v sccache)" SCCACHE_DIR=/tmp/sccache
rm -rf /tmp/bt
t B_sccache_fill_clippy clippy
rm -rf /tmp/bt
t B_sccache_hit_clippy clippy
INNER
# The flake's nextest check also provides fish, zsh and pwsh; match it.
t B_total nix shell --inputs-from . nixpkgs#fish nixpkgs#zsh nixpkgs#powershell nixpkgs#sccache nixpkgs#util-linux -c nix develop --accept-flake-config -c bash /tmp/measure/inner.sh
