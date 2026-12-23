#!/usr/bin/env bash
set -euo pipefail

# cargo-fuzz needs `cargo +nightly`, which only rustup's proxies
# provide, so the flake's pinned toolchain stays untouched. Tasks run with
# their own writable HOME, and rustup's proxies look for their toolchains
# under it, so rustup has to live there too: a `rustup` found on PATH
# points at the host's home and fails here.
if [[ ! -x "$HOME/.cargo/bin/rustup" ]]; then
	curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none
fi
export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install nightly --profile minimal
cargo +nightly install cargo-fuzz --locked --version 0.13.2

# libFuzzer's C++ runtime is linked dynamically against the compiler's
# libstdc++, which the task's hermetic environment does not put on the
# loader path. Ask the compiler where it is.
libstdcxx="$(cc -print-file-name=libstdc++.so.6)"
if [[ "$libstdcxx" == /* ]]; then
	export LD_LIBRARY_PATH="$(dirname "$(readlink -f "$libstdcxx")")${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi

seconds="${FUZZ_SECONDS:-120}"
fuzz="--fuzz-dir tools/fuzz"
for target in $(cargo +nightly fuzz list $fuzz); do
	echo "::group::fuzz $target (${seconds}s)"
	cargo +nightly fuzz run $fuzz "$target" -- -max_total_time="$seconds"
	echo "::endgroup::"
done
