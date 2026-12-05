#!/usr/bin/env bash
set -euo pipefail

# cargo-fuzz needs `cargo +nightly`, which only rustup's proxies
# provide, so the flake's pinned toolchain stays untouched.
if ! command -v rustup >/dev/null 2>&1; then
	curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
fi
export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install nightly --profile minimal
cargo +nightly install cargo-fuzz --locked --version 0.13.2

seconds="${FUZZ_SECONDS:-120}"
fuzz="--fuzz-dir tools/fuzz"
for target in $(cargo +nightly fuzz list $fuzz); do
	echo "::group::fuzz $target (${seconds}s)"
	cargo +nightly fuzz run $fuzz "$target" -- -max_total_time="$seconds"
	echo "::endgroup::"
done
