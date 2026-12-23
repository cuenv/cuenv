package contributors

import "github.com/cuenv/cuenv/schema"

// #Cuenv installs or builds cuenv in CI environments.
//
// Always active - cuenv is needed to run tasks.
// The installation method depends on config.ci.cuenv.source:
// - release (default): Download pre-built binary from GitHub Releases
// - git: Build from git checkout (requires Nix)
// - nix: Install via Nix flake
// - homebrew: Install via Homebrew tap (no Nix required)
//
// Injects tasks:
// - cuenv:contributor:cuenv.setup: Sets up cuenv for the CI environment
//
// Usage:
//
//	import "github.com/cuenv/cuenv/contrib/contributors"
//
//	ci: contributors: [contributors.#Cuenv]
#Cuenv: schema.#Contributor & {
	id: "cuenv"
	when: always: true
	tasks: [{
		id:       "cuenv.setup"
		label:    "Setup cuenv"
		priority: 10
		env: GITHUB_TOKEN: "${{ secrets.GITHUB_TOKEN }}"
		script: """
			platform="$(uname -s)-$(uname -m)"
			case "$platform" in
			  Linux-x86_64|Linux-amd64) cuenv_asset="cuenv-linux-x64" ;;
			  Linux-aarch64|Linux-arm64) cuenv_asset="cuenv-linux-arm64" ;;
			  Darwin-arm64) cuenv_asset="cuenv-darwin-arm64" ;;
			  *) echo "Unsupported platform: $platform" >&2; exit 1 ;;
			esac
			cuenv_version="${CUENV_VERSION}"
			if [ -z "$cuenv_version" ]; then
			  cuenv_version="latest"
			fi
			if [ "$cuenv_version" = "latest" ]; then
			  cuenv_url="https://github.com/cuenv/cuenv/releases/latest/download/${cuenv_asset}"
			else
			  cuenv_url="https://github.com/cuenv/cuenv/releases/download/${cuenv_version}/${cuenv_asset}"
			fi
			cuenv_tmp="$(mktemp -d)"
			curl -fsSL -o "$cuenv_tmp/$cuenv_asset" "$cuenv_url" || exit 1
			if ! curl -fsSL -o "$cuenv_tmp/$cuenv_asset.sha256" "$cuenv_url.sha256"; then
			  echo "No checksum is published for $cuenv_asset ($cuenv_version); cuenv will not install an unverified binary. Use a release that publishes $cuenv_asset.sha256." >&2
			  exit 1
			fi
			if command -v sha256sum >/dev/null 2>&1; then
			  (cd "$cuenv_tmp" && sha256sum -c "$cuenv_asset.sha256") || exit 1
			else
			  (cd "$cuenv_tmp" && shasum -a 256 -c "$cuenv_asset.sha256") || exit 1
			fi
			install -m 0755 "$cuenv_tmp/$cuenv_asset" /usr/local/bin/cuenv || exit 1
			rm -rf "$cuenv_tmp"
			/usr/local/bin/cuenv sync ci
			"""
	}]
}

// #CuenvRelease installs cuenv from GitHub Releases (default mode)
// No Nix dependency required.
#CuenvRelease: schema.#Contributor & {
	id: "cuenv"
	when: cuenvSource: ["release"]
	tasks: [{
		id:       "cuenv.setup"
		label:    "Setup cuenv (release)"
		priority: 10
		env: GITHUB_TOKEN: "${{ secrets.GITHUB_TOKEN }}"
		script: """
			platform="$(uname -s)-$(uname -m)"
			case "$platform" in
			  Linux-x86_64|Linux-amd64) cuenv_asset="cuenv-linux-x64" ;;
			  Linux-aarch64|Linux-arm64) cuenv_asset="cuenv-linux-arm64" ;;
			  Darwin-arm64) cuenv_asset="cuenv-darwin-arm64" ;;
			  *) echo "Unsupported platform: $platform" >&2; exit 1 ;;
			esac
			cuenv_version="${CUENV_VERSION}"
			if [ -z "$cuenv_version" ]; then
			  cuenv_version="latest"
			fi
			if [ "$cuenv_version" = "latest" ]; then
			  cuenv_url="https://github.com/cuenv/cuenv/releases/latest/download/${cuenv_asset}"
			else
			  cuenv_url="https://github.com/cuenv/cuenv/releases/download/${cuenv_version}/${cuenv_asset}"
			fi
			cuenv_tmp="$(mktemp -d)"
			curl -fsSL -o "$cuenv_tmp/$cuenv_asset" "$cuenv_url" || exit 1
			if ! curl -fsSL -o "$cuenv_tmp/$cuenv_asset.sha256" "$cuenv_url.sha256"; then
			  echo "No checksum is published for $cuenv_asset ($cuenv_version); cuenv will not install an unverified binary. Use a release that publishes $cuenv_asset.sha256." >&2
			  exit 1
			fi
			if command -v sha256sum >/dev/null 2>&1; then
			  (cd "$cuenv_tmp" && sha256sum -c "$cuenv_asset.sha256") || exit 1
			else
			  (cd "$cuenv_tmp" && shasum -a 256 -c "$cuenv_asset.sha256") || exit 1
			fi
			install -m 0755 "$cuenv_tmp/$cuenv_asset" /usr/local/bin/cuenv || exit 1
			rm -rf "$cuenv_tmp"
			/usr/local/bin/cuenv sync -A
			"""
	}]
}

// #CuenvGit builds cuenv from git checkout using Nix.
// Requires Nix to be available from the runner or an earlier contributor.
#CuenvGit: schema.#Contributor & {
	id: "cuenv"
	when: cuenvSource: ["git"]
	tasks: [{
		id:       "cuenv.setup"
		label:    "Build cuenv"
		priority: 10
		env: GITHUB_TOKEN: "${{ secrets.GITHUB_TOKEN }}"
		script: """
			if ! command -v nix >/dev/null 2>&1; then
				if [ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]; then
					. /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
				else
					. "$HOME/.nix-profile/etc/profile.d/nix.sh"
				fi
			fi
			nix develop -c cargo build --release -p cuenv
			echo "$(pwd)/target/release" >> "$GITHUB_PATH" 2>/dev/null || echo "$(pwd)/target/release" >> "$BUILDKITE_ENV_FILE" 2>/dev/null || true
			./target/release/cuenv sync ci
			"""
	}]
}

// #CuenvNative builds cuenv using the native Rust toolchain (no Nix)
#CuenvNative: schema.#Contributor & {
	id: "cuenv"
	when: cuenvSource: ["native"]
	tasks: [
		{
			id:       "cuenv.setup.rust"
			label:    "Setup Rust"
			priority: 6
			provider: github: uses: "dtolnay/rust-toolchain@stable"
		},
		{
			id:       "cuenv.setup.go"
			label:    "Setup Go"
			priority: 6
			provider: github: {
				uses: "actions/setup-go@v7"
				with: {
					"go-version-file":       "crates/cuengine/go.mod"
					"cache-dependency-path": "crates/cuengine/go.sum"
				}
			}
		},
		{
			id:        "cuenv.setup"
			label:     "Build cuenv"
			priority:  10
			dependsOn: ["cuenv.setup.rust", "cuenv.setup.go"]
			env: GITHUB_TOKEN: "${{ secrets.GITHUB_TOKEN }}"
			script: """
				cargo build --release -p cuenv
				echo "$(pwd)/target/release" >> "$GITHUB_PATH" 2>/dev/null || echo "$(pwd)/target/release" >> "$BUILDKITE_ENV_FILE" 2>/dev/null || true
				./target/release/cuenv sync ci
				"""
		},
	]
}

// #CuenvFromArtifact sets up cuenv from a previously built artifact
// Used by CI jobs that depend on the build.cuenv job
#CuenvFromArtifact: schema.#Contributor & {
	id: "cuenv"
	when: cuenvSource: ["artifact"]
	tasks: [{
		id:       "cuenv.setup"
		label:    "Setup cuenv (from artifact)"
		priority: 10
		script: """
			chmod +x target/release/cuenv
			echo "$(pwd)/target/release" >> "$GITHUB_PATH" 2>/dev/null || echo "$(pwd)/target/release" >> "$BUILDKITE_ENV_FILE" 2>/dev/null || true
			./target/release/cuenv sync ci
			"""
	}]
}

// #CuenvNix builds cuenv from the checked-out repository flake.
// Requires Nix to be available from the runner or an earlier contributor.
#CuenvNix: schema.#Contributor & {
	id: "cuenv"
	when: cuenvSource: ["nix"]
	tasks: [{
		id:       "cuenv.setup"
		label:    "Build cuenv (nix)"
		priority: 10
		env: GITHUB_TOKEN: "${{ secrets.GITHUB_TOKEN }}"
		script: """
			if ! command -v nix >/dev/null 2>&1; then
				if [ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]; then
					. /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
				else
					. "$HOME/.nix-profile/etc/profile.d/nix.sh"
				fi
			fi
			nix build .#cuenv -L --accept-flake-config
			echo "$(pwd)/result/bin" >> "$GITHUB_PATH" 2>/dev/null || echo "$(pwd)/result/bin" >> "$BUILDKITE_ENV_FILE" 2>/dev/null || true
			./result/bin/cuenv sync ci
			"""
	}]
}

// #CuenvHomebrew installs cuenv via Homebrew tap
// No Nix dependency required.
#CuenvHomebrew: schema.#Contributor & {
	id: "cuenv"
	when: cuenvSource: ["homebrew"]
	tasks: [{
		id:       "cuenv.setup"
		label:    "Setup cuenv (homebrew)"
		priority: 10
		env: GITHUB_TOKEN: "${{ secrets.GITHUB_TOKEN }}"
		command: "brew"
		args: ["install", "cuenv/cuenv/cuenv"]
	}, {
		id:        "cuenv.sync"
		label:     "Sync cuenv tools"
		priority:  11
		dependsOn: ["cuenv.setup"]
		command:   "cuenv"
		args: ["sync", "-A"]
	}]
}
