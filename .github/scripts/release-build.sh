#!/usr/bin/env bash
set -euo pipefail

repo_root="$(pwd -P)"
case "${CUENV_ARCH:-}:$(uname -s):$(uname -m)" in
	linux-x64:Linux:x86_64 | linux-arm64:Linux:x86_64 | linux-arm64:Linux:aarch64)
		;;
	darwin-arm64:Darwin:arm64)
		;;
	*)
		echo "Unsupported release target or host: CUENV_ARCH=${CUENV_ARCH:-unset}, $(uname -s) $(uname -m)" >&2
		exit 1
		;;
esac

output="$repo_root/target/release/cuenv"
if [[ -e "$output" || -L "$output" ]]; then
	echo "Refusing to overwrite existing release output: $output" >&2
	exit 1
fi

# The flake builds every release binary: static musl for Linux, a macOS 11
# build re-linked against the system libiconv for macOS, with the
# dependencies in their own derivations so Cachix serves them across releases.
# Each output's install check already ran `cuenv release verify`; the checks
# below stay as an independent second look at the same file.
out="$(nix build ".#release-$CUENV_ARCH" --accept-flake-config --no-link --print-out-paths)"
binary="$out/bin/cuenv"

if [[ "$CUENV_ARCH" == linux-* ]]; then
	headers="$(readelf --wide --program-headers "$binary")"
	dynamic="$(readelf --wide --dynamic "$binary" 2>/dev/null || true)"
	# A static musl executable asks for no loader and no shared library.
	if [[ "$headers" == *"Requesting program interpreter"* ]]; then
		echo "Release binary requests a program interpreter; it must be static" >&2
		exit 1
	fi
	if [[ "$dynamic" == *"(NEEDED)"* ]]; then
		echo "Release binary needs shared libraries; it must be static" >&2
		exit 1
	fi
	if [[ "$headers$dynamic" == *"/nix/store/"* ]]; then
		echo "Release binary references a Nix store runtime dependency" >&2
		exit 1
	fi
	if [[ "$CUENV_ARCH:$(uname -m)" == linux-arm64:x86_64 ]]; then
		# A cross-compiled binary can't run on this host, so emulate it.
		runner=(qemu-aarch64)
	else
		runner=()
	fi
else
	# otool prints the file's own path first; only its contents matter.
	load_commands="$(otool -l "$binary" | tail -n +2)"
	linked_libraries="$(otool -L "$binary" | tail -n +2)"
	if [[ "$load_commands" == *"/nix/store/"* || "$linked_libraries" == *"/nix/store/"* ]]; then
		echo "Release binary references a Nix store runtime dependency:" >&2
		{ printf '%s\n' "$load_commands"; printf '%s\n' "$linked_libraries"; } | grep -n "/nix/store/" >&2 || true
		exit 1
	fi
	minimum="$(printf '%s\n' "$load_commands" | awk '
		$1 == "cmd" && ($2 == "LC_BUILD_VERSION" || $2 == "LC_VERSION_MIN_MACOSX") { in_version = 1; next }
		in_version && ($1 == "minos" || $1 == "version") { print $2; exit }
		in_version && $1 == "cmd" { in_version = 0 }
	')"
	if [[ ! "$minimum" =~ ^11\.0(\.0)?$ ]]; then
		echo "Release binary has unexpected macOS deployment target: ${minimum:-unknown}" >&2
		exit 1
	fi
	runner=()
fi

"${runner[@]}" "$binary" --version
"${runner[@]}" "$binary" env print --path examples/env-basic --package examples --exec psql --output json \
	| jq -e '.DATABASE_URL == "postgres://localhost/mydb" and .PORT == "3000"' > /dev/null

mkdir -p "$(dirname "$output")"
# noclobber keeps direct invocation from overwriting an existing user build.
set -o noclobber
cat "$binary" > "$output"
chmod 755 "$output"
echo "Verified release binary: $output"
