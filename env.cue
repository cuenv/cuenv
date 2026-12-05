@extern(embed)

package cuenv

import (
	"list"

	"github.com/cuenv/cuenv/schema"
	xCodecov "github.com/cuenv/cuenv/contrib/codecov"
	xContributors "github.com/cuenv/cuenv/contrib/contributors"
	xNix "github.com/cuenv/cuenv/contrib/nix"
)

// Command template for cargo tasks
#cargo: schema.#Task & {command: "cargo"}

// Shared input patterns for Rust tasks
let _baseInputs = [
	"Cargo.toml",
	"Cargo.lock",
	"crates/**",
]

// The files the flake builds from. flake.nix reads the same list, so a task
// that runs the flake in its exec root evaluates exactly the derivations a git
// checkout does: same store paths, same binary-cache hits. `flake-source-check`
// fails when the two drift.
_flakeSourceFiles: _ @embed(file="nix/source-files.json")

let _flakeInputs = list.Concat([
	["flake.nix", "flake.lock"],
	_flakeSourceFiles.files,
	_flakeSourceFiles.fmtFiles,
	_flakeSourceFiles.rustStyleFiles,
	_flakeSourceFiles.cuettyFiles,
	[for tree in _flakeSourceFiles.trees {"\(tree)/**"}],
	[for tree in _flakeSourceFiles.fmtTrees {"\(tree)/**"}],
	[for tree in _flakeSourceFiles.rustStyleInputTrees {"\(tree)/**"}],
	[for tree in _flakeSourceFiles.cueTrees {"\(tree)/**/*.cue"}],
	[for tree in _flakeSourceFiles.cuettyTrees {"\(tree)/**"}],
	[for tree in _flakeSourceFiles.specTrees {"\(tree)/**"}],
])

let _schemaDocsInputs = [
	"AGENTS.md",
	"readme.md",
	"llms.txt",
	"env.cue",
	"schema/**",
	"docs/design/specs/schema-coverage-matrix.md",
	"docs/src/content/docs/decisions/adrs/adr-0006-library-first-provider-system.mdx",
	"docs/src/content/docs/decisions/adrs/adr-0009-single-internal-sync-registry.md",
	"docs/src/content/docs/explanation/**",
	"docs/src/content/docs/reference/**",
	"docs/src/content/docs/agents/**",
	"docs/src/content/docs/index.mdx",
	"docs/src/content/docs/tutorials/**",
	"docs/src/content/docs/how-to/**",
	".agents/skills/**",
	"prompts/**",
	"scripts/check-schema-docs.sh",
]

schema.#Project & {
	name: "cuenv"

	// Alias to avoid scoping conflict with pipeline's tasks field
	let _t = tasks

	// ============================================================================
	// Runtime Configuration
	// ============================================================================

	runtime: schema.#NixRuntime

	// ============================================================================
	// Hooks & Formatters
	// ============================================================================

	hooks: onEnter: nix: xNix.#NixFlake

	formatters: rust: {edition: "2024"}

	// ============================================================================
	// Configuration
	// ============================================================================

	// Build cuenv from the checked-out repository flake in CI when the workflow itself
	// needs cuenv (for example sync-check and release orchestration).
	config: ci: cuenv: {source: "nix", version: "self"}

	// ============================================================================
	// Environment Variables
	// ============================================================================

	env: {
		CLOUDFLARE_ACCOUNT_ID: "0aeb879de8e3cdde5fb3d413025222ce"

		environment: production: {
			CLOUDFLARE_API_TOKEN: schema.#OnePasswordRef & {ref: "op://cuenv-github/cloudflare/password"}
			CODECOV_TOKEN: schema.#OnePasswordRef & {ref: "op://cuenv-github/codecov/password"}
			VSCE_PAT: schema.#OnePasswordRef & {ref: "op://cuenv-github/visual-studio-code/password"}
		}
	}

	// ============================================================================
	// CI Configuration
	// ============================================================================

	ci: {
		// Emit workflows for GitHub Actions only
		providers: ["github"]

		contributors: [
			xContributors.#NamespaceCache,
			xContributors.#Nix,
			xContributors.#Cachix & {
				// Install the client from our locked nixpkgs input, with upstream
				// binary substitution instead of an unpinned installer expression.
				tasks: [{provider: github: with: installCommand: "nix profile install --option flake-registry '' --inputs-from . nixpkgs#cachix"}]
			},
			xContributors.#CuenvNix,
			xContributors.#OnePassword,
			xCodecov.#Codecov,
			xContributors.#CueRegistryTrustedPublishing,
		]

		provider: github: {
			runner: "namespace-profile-cuenv-linux-x86"

			// The linux-arm64 release binary is cross-compiled on x86, which is
			// about three times faster than building on the ARM runner. The
			// `arm` pipeline still builds natively on real ARM hardware.
			runners: arch: {
				"linux-x64":    "namespace-profile-cuenv-linux-x86"
				"linux-arm64":  "namespace-profile-cuenv-linux-x86"
				"darwin-arm64": "namespace-profile-cuenv-macos-arm64"
			}

			// Each Linux runner mounts a Namespace cache volume at /nix, so a
			// job finds the store a previous job on that volume left behind;
			// anything missing comes from cache.nixos.org or is built. The
			// runner profiles need a cache volume; macOS jobs skip it.
			//
			// No Hestia: it kept its packs in the GitHub Actions cache, which
			// is scoped per ref, capped per repository and rate limited, and
			// once the volume was warm it served no path to any job (Linux or
			// macOS) while still uploading over a GiB per job.
			namespaceCache: {}

			// Publish built paths to the public cache so consumers of the flake
			// can substitute cuenv instead of compiling it.
			cachix: name: "cuenv"

			trustedPublishing: cueRegistry: true

			artifacts: {
				paths: [".cuenv/reports/"]
				ifNoFilesFound: "ignore"
			}
		}

		pipelines: {
			"sync-check": {
				when: {
					branch:      "main"
					pullRequest: true
				}
				provider: github: permissions: "id-token": "write"
				tasks: [
					_t.ci."sync-check",
					_t.ci."schema-docs-check",
					_t.ci."schema-compat",
					_t.ci."flake-source-check",
				]
			}

			ci: {
				mode: "expanded"
				when: {
					branch:      "main"
					pullRequest: true
				}
				provider: github: permissions: "id-token": "write"
				tasks: [_t.checks]
			}

			// `checks.audit` audits against the RustSec database pinned in
			// flake.lock, so it stays reproducible and never catches an advisory
			// published after the pin. This pipeline audits against the live
			// database every day and on every push to main, so a new advisory
			// turns main red the day it lands instead of whenever the pin moves.
			advisories: {
				when: {
					branch:    "main"
					scheduled: "17 6 * * *"
					manual:    true
				}
				tasks: [_t.security.audit]
			}

			// Coverage-guided fuzzing of the parsers and secret redaction. Needs
			// nightly Rust, so it runs nightly and on demand, never per pull request:
			//   gh workflow run cuenv-fuzz.yml --ref <branch>
			fuzz: {
				when: {
					scheduled: "43 3 * * *"
					manual:    true
				}
				tasks: [_t.fuzz]
			}

			// Pull requests validate x86_64 Linux only. macOS checks run after
			// merge, and on demand for a branch that needs them sooner:
			//   gh workflow run cuenv-darwin.yml --ref <branch>
			darwin: {
				mode: "expanded"
				when: {
					branch: "main"
					manual: true
				}
				tasks: [
					{
						task: _t.darwin.clippy
						matrix: arch: ["darwin-arm64"]
					},
					{
						task: _t.darwin.nextest
						matrix: arch: ["darwin-arm64"]
					},
				]
			}

			// Builds and smoke-tests the flake package on real ARM hardware after
			// merge, and publishes it for flake users. It doesn't hold up releases.
			arm: {
				mode: "expanded"
				when: {
					branch: "main"
					manual: true
				}
				provider: github: runner: "namespace-profile-cuenv-linux-arm64"
				tasks: [_t.arm.cuenv]
			}

			// Runs the release binary builds and publishes nothing:
			//   gh workflow run cuenv-release-dry-run.yml --ref <branch>
			"release-dry-run": {
				mode: "expanded"
				when: manual: true
				tasks: [{
					task: _t.cargo.build
					matrix: arch: ["linux-x64", "linux-arm64", "darwin-arm64"]
				}]
			}

			// Every pull request that touches the docs gets a Worker Preview of
			// cuenv.dev. Its URL is a pipeline annotation, so it shows in the
			// check run, the job summary and cuenv's PR comment.
			"docs-preview": {
				environment: "production"
				when: pullRequest: true
				provider: github: permissions: {
					"id-token":      "write"
					"pull-requests": "write"
				}
				tasks: [_t.docs.preview]
				annotations: "Docs preview": schema.#TaskCaptureRef & {
					cuenvTask:    "docs.preview"
					cuenvCapture: "url"
				}
			}

			release: {
				environment: "production"
				when: {
					release: ["published"]
					manual: tag_name: {
						description: "Tag to release (e.g., v0.16.0)"
						required:    true
						type:        "string"
					}
				}
				provider: github: permissions: {
					contents:   "write"
					"id-token": "write"
				}
				tasks: [
					{
						task: _t.cargo.build
						matrix: arch: ["linux-x64", "linux-arm64", "darwin-arm64"]
					},
					{
						task: _t.publish.github
						artifacts: [{
							from:   "cargo.build"
							to:     "dist"
							filter: ""
						}]
						params: {
							tag:   "${{ github.ref_name }}"
							paths: "dist/**/*"
						}
					},
					_t.publish.cue,
					_t.publish.homebrew,
					_t.docs.deploy,
				]
			}
		}
	}

	// ============================================================================
	// Tasks
	// ============================================================================

	tasks: {
		// --- CI Internal ---
		ci: {
			type: "group"

			"sync-check": schema.#Task & {
				// Runs the cuenv on the host PATH.
				hermetic: false
				command:  "cuenv"
				args: ["sync", "--check"]
				inputs: ["env.cue", "schema/**", "contrib/**", "cuenv.lock"]
			}

			"schema-docs-check": schema.#Task & {
				command: "bash"
				args: ["scripts/check-schema-docs.sh"]
				inputs: _schemaDocsInputs
				hermetic: {passthrough: ["PATH"]}
			}

			// The flake's derivation paths as a task exec root sees them: only
			// the declared inputs, no git metadata.
			"flake-drv-paths": schema.#Task & {
				hermetic: {passthrough: ["PATH"]}
				command: "bash"
				args: ["scripts/flake-drv-paths.sh", "target/flake-drv-paths/exec-root.txt"]
				inputs: list.Concat([_flakeInputs, ["scripts/flake-drv-paths.sh"]])
				outputs: ["target/flake-drv-paths/exec-root.txt"]
			}

			// Fails when a task that runs the flake would evaluate different
			// derivations than the checkout: a file the flake reads that is
			// missing from nix/source-files.json, or a source filter that
			// depends on the directory's surroundings. Either one silently
			// turns binary-cache hits into full rebuilds.
			"flake-source-check": schema.#Task & {
				// Evaluates the checkout itself, git metadata included.
				hermetic: false
				dependsOn: [_t.ci."flake-drv-paths"]
				script: """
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
					"""
				inputs: [{task: "ci.flake-drv-paths"}, "scripts/flake-drv-paths.sh"]
			}

			// Evaluates every example and tests/schema-compat fixture as a
			// consumer module at language v0.18.0. Installs configured
			// CUE releases with `go install`.
			"schema-compat": schema.#Task & {
				command: "bash"
				args: ["scripts/check-schema-compat.sh"]
				inputs: [
					"scripts/check-schema-compat.sh",
					"cue.mod/**",
					"schema/**",
					"contrib/**",
					"examples/**",
					"tests/schema-compat/**",
				]
				hermetic: {passthrough: ["PATH"]}
			}
		}

		// --- CI Check (flake-owned lint, tests, security) ---
		check: schema.#Task & {
			command: "nix"
			args: ["flake", "check", "-L", "--accept-flake-config"]
			inputs: _flakeInputs
		}

		checks: {
			type: "group"

			// There is no `cuenv` check here on purpose. `checks.x86_64-linux.cuenv`
			// is the same derivation as `packages.x86_64-linux.cuenv`, and the
			// `sync-check` pipeline's bootstrap (`nix build .#cuenv`, because of
			// `ci.cuenv.version: "self"`) builds and smoke-tests it on every trigger of
			// this pipeline except a change to `cuenv-ci.yml` alone. Listing it here
			// would compile the same derivation twice at once. If `sync-check` is
			// narrowed or removed, or `ci.cuenv.source` stops being `nix`, list it
			// here again.
			audit: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-audit", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			bdd: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-bdd", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			// The parameter-style check enforces the no-bool / at-most-three
			// parameter rule; it shares the clippy runner. So does the Go
			// bridge's `go vet` and test suite: no Rust derivation waits for it,
			// so it runs beside the Rust build instead of in front of it.
			clippy: schema.#Task & {
				command: "nix"
				args: [
					"build",
					".#checks.x86_64-linux.cuenv-clippy",
					".#checks.x86_64-linux.cuenv-rust-parameter-style",
					".#checks.x86_64-linux.cuenv-cue-bridge-test",
					"-L",
					"--accept-flake-config",
				]
				inputs: _flakeInputs
			}

			deny: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-deny", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			fmt: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-fmt", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			doctest: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-doctest", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			// Runs the ignored infrastructure suites against sqld and real/fake
			// Terraform providers inside the Nix sandbox. The suite is built from
			// the fake provider and numeric-interop checks, so naming them here
			// costs nothing and keeps them covered if that ever changes.
			"infrastructure-e2e": schema.#Task & {
				command: "nix"
				args: [
					"build",
					".#checks.x86_64-linux.cuenv-infrastructure-e2e",
					".#checks.x86_64-linux.cuenv-fake-terraform-provider",
					".#checks.x86_64-linux.cuenv-numeric-interop",
					"-L",
					"--accept-flake-config",
				]
				inputs: _flakeInputs
			}

			// cuetty is a separate Cargo workspace that links cuengine, so a
			// release that misses `apps/cuetty/Cargo.lock` fails here. Its four
			// checks share one job, so a pull request takes one runner, not four.
			cuetty: schema.#Task & {
				command: "nix"
				args: [
					"build",
					".#checks.x86_64-linux.cuetty",
					".#checks.x86_64-linux.cuetty-test",
					".#checks.x86_64-linux.cuetty-clippy",
					".#checks.x86_64-linux.cuetty-fmt",
					"-L",
					"--accept-flake-config",
				]
				inputs: _flakeInputs
			}

			nextest: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-nextest", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			// Model-checks the Quint specs in specs/quint with TLC.
			quint: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.x86_64-linux.cuenv-quint-specs", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}
		}

		// The same flake checks built for aarch64-darwin. They run on the macOS
		// runner only (see the `darwin` pipeline), so platform-specific code paths
		// (process handling, file systems, the Go bridge) are compiled and tested
		// on macOS for every push to main, not only at release time. The Go
		// bridge's own tests are a separate flake check, built here too.
		darwin: {
			type: "group"

			clippy: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.aarch64-darwin.cuenv-clippy", ".#checks.aarch64-darwin.cuenv-cue-bridge-test", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}

			nextest: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.aarch64-darwin.cuenv-nextest", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}
		}

		// The flake package built for aarch64-linux. It runs on the ARM runner
		// only (see the `arm` pipeline).
		arm: {
			type: "group"

			cuenv: schema.#Task & {
				command: "nix"
				args: ["build", ".#checks.aarch64-linux.cuenv", ".#checks.aarch64-linux.cuenv-cue-bridge-test", "-L", "--accept-flake-config"]
				inputs: _flakeInputs
			}
		}

		// --- Linting ---
		lint: #cargo & {
			args: ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]
			inputs: _baseInputs
			dependsOn: [cargo.compile]
		}

		// --- Testing ---
		tests: {
			type: "group"
			dependsOn: [cargo.compile]

			unit: #cargo & {
				args: ["nextest", "run", "--workspace", "--all-features"]
				inputs: list.Concat([_baseInputs, ["_tests/**", "examples/**", "schema/**", "cue.mod/**", ".agents/skills/**"]])
			}

			doc: #cargo & {
				args: ["test", "--doc", "--workspace"]
				inputs: _baseInputs
			}

			bdd: #cargo & {
				args: ["test", "--test", "bdd"]
				inputs: list.Concat([_baseInputs, ["_tests/**", "schema/**", "cue.mod/**"]])
				outputs: [".test"]
			}
		}

		// --- Security & Quality ---
		security: {
			type: "group"

			deny: #cargo & {
				args: ["deny", "check", "bans", "licenses"]
				inputs: list.Concat([_baseInputs, ["deny.toml"]])
			}

			audit: schema.#Task & {
				script: """
					#!/usr/bin/env bash
					set -euo pipefail

					audit_db="$(mktemp -d "${TMPDIR:-/tmp}/cuenv-audit-db.XXXXXX")"
					trap 'rm -rf "$audit_db"' EXIT

					git clone --quiet https://github.com/RustSec/advisory-db.git "$audit_db"
					find "$audit_db" -name '*.md' -exec sed -E -i.bak '/^cvss = "CVSS:4\\.0\\//d' {} +
					find "$audit_db" -name '*.bak' -delete

					# The yanked check reads the crates.io index cache that
					# `--no-fetch` never fills. A runner without a warm cache
					# (a cold Namespace volume) reports every crate as "not in the
					# index" and fails whatever the advisories say, so fill it.
					cargo fetch --locked

					# Ignores live in .cargo/audit.toml, shared with the pinned
					# `checks.audit` flake check.
					cargo audit --db "$audit_db" --no-fetch --deny warnings
					"""
				inputs: list.Concat([_baseInputs, [".cargo/audit.toml"]])
			}
		}

		// --- Fuzzing ---
		// Coverage-guided fuzzing of the parsers and redaction (`tools/fuzz/`). It
		// needs a nightly toolchain and sanitizer flags, so it never runs on
		// pull requests: the `fuzz` pipeline runs it nightly and on demand.
		// The property tests in the workspace cover the same code on every PR.
		fuzz: schema.#Task & {
			script: """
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
				"""
			inputs: [
				"Cargo.toml",
				"Cargo.lock",
				"crates/**",
				"tools/fuzz/**",
			]
		}

		sbom: #cargo & {
			args: ["cyclonedx", "--override-filename", "sbom.json"]
			inputs: _baseInputs
			outputs: ["sbom.json"]
		}

		coverage: #cargo & {
			args: ["llvm-cov", "nextest", "--workspace", "--all-features", "--lcov", "--output-path", "lcov.info"]
			inputs: list.Concat([_baseInputs, ["_tests/**", "examples/**", "schema/**", "cue.mod/**", ".agents/skills/**"]])
			outputs: ["lcov.info"]
			labels: ["coverage"]
		}

		// --- Benchmarks ---
		bench: #cargo & {
			args: ["bench", "--workspace", "--no-fail-fast"]
			inputs: _baseInputs
		}

		// --- Documentation ---
		docs: {
			type: "group"

			build: schema.#Task & {
				hermetic: {passthrough: ["PATH"]}
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					bun install --frozen-lockfile
					cd docs
					bun run build
					"""]
				inputs: [
					"package.json",
					"bun.lock",
					"integrations/*/package.json",
					"docs/**",
				]
				outputs: ["docs/dist"]
			}

			deploy: schema.#Task & {
				// The task output carries docs/dist; this adds Wrangler's config.
				hermetic: {passthrough: ["PATH"]}
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					bun install --frozen-lockfile
					cd docs
					bunx --no-install wrangler deploy
					"""]
				dependsOn: [_t.docs.build]
				inputs: [
					{task: "docs.build"},
					"package.json",
					"bun.lock",
					"integrations/*/package.json",
					"docs/package.json",
					"docs/wrangler.jsonc",
				]
			}

			preview: schema.#Task & {
				// Uploads docs/dist as the `pr-<number>` Preview of the Worker and
				// prints its URL for the `url` capture. Requires wrangler 4.135+.
				hermetic: {passthrough: ["PATH"]}
				env: REF: schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
				captures: url: pattern: "(?m)^Docs preview: (https://\\S+)$"
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					# Pull request runs check out refs/pull/<number>/merge.
					pr="${REF%%/*}"
					if ! [[ "$pr" =~ ^[0-9]+$ ]]; then
						echo "docs.preview runs on pull requests only (ref: $REF)" >&2
						exit 1
					fi

					bun install --frozen-lockfile
					cd docs
					output="$(bunx --no-install wrangler preview --name "pr-$pr" --message "PR #$pr" --json)"
					printf '%s\\n' "$output"
					# Wrangler prints upload progress to stdout before the JSON.
					json="$(sed -n '/^{/,$p' <<<"$output")"
					if ! url="$(jq -er '.preview.urls[0] // empty' <<<"$json")"; then
						echo "Preview pr-$pr has no URL. Enable Preview URLs on the Worker" >&2
						echo "(preview_urls in wrangler.jsonc takes effect on wrangler deploy)." >&2
						exit 1
					fi

					echo "Docs preview: $url"
					"""]
				dependsOn: [_t.docs.build]
				inputs: [
					{task: "docs.build"},
					"package.json",
					"bun.lock",
					"integrations/*/package.json",
					"docs/package.json",
					"docs/wrangler.jsonc",
				]
			}
		}

		// --- Build & Release ---
		cargo: {
			type: "group"

			compile: #cargo & {
				args: ["build", "--workspace", "--all-targets", "--all-features"]
				inputs: _baseInputs
			}

			// GitHub release binaries use their own toolchain and portable Go
			// bridge. The public flake package is the Nix-native CLI.
			build: schema.#Task & {
				// Needs nothing from cuenv, so release jobs don't wait for a build
				// of it, and the jobs producing release binaries hold no 1Password token.
				ci: github: execution: "direct"
				hermetic: {passthrough: ["PATH"]}
				env: CUENV_ARCH: schema.#EnvPassthrough & {name: "CUENV_ARCH"}
				command: "nix"
				args:    ["develop", "--accept-flake-config", "--no-write-lock-file", "--file", ".github/release-tools.nix", "--command", "bash", ".github/scripts/release-build.sh"]
				inputs:  list.Concat([_flakeInputs, [".github/release-tools.nix", ".github/scripts/release-build.sh"]])
				outputs: ["target/release/cuenv"]
			}

			quick: #cargo & {
				args: ["build", "--workspace", "--all-features", "--profile", "quick"]
				inputs: _baseInputs
			}

			install: #cargo & {
				args: ["install", "--path", "./crates/cuenv"]
				inputs: _baseInputs
			}
		}

		cross: {
			type: "group"

			linux: schema.#Task & {
				hermetic: {passthrough: ["PATH"]}
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					nix build .#cuenv -L --accept-flake-config
					"""]
				inputs: _flakeInputs
				outputs: ["result/bin/cuenv"]
			}
		}

		// --- Publishing ---
		publish: {
			type: "group"

			github: schema.#Task & {
				ci: github: permissions: contents: "write"
				// Stage CI-downloaded binaries and explicitly pass release context.
				hermetic: {passthrough: ["PATH"]}
				env: {
					TAG: schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
					GH_TOKEN: schema.#EnvPassthrough & {name: "GITHUB_TOKEN"}
				}
				inputs: ["dist/*/cuenv"]
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					for dir in dist/*/; do
						platform=$(basename "$dir")
						cp "$dir/cuenv" "dist/cuenv-$platform"
					done
					gh release upload "$TAG" -R cuenv/cuenv dist/cuenv-*
					"""]
				outputs: ["dist/cuenv-*"]
			}

			cue: schema.#Task & {
				// CUE's git source publishes the complete tracked module tree.
				// Publishing uses the caller's CUE auth configuration under HOME.
				hermetic: false
				env: TAG: schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					task_root="$PWD"
					source_root="$task_root/.cuenv-source"
					mkdir -p .cuenv-cache .cuenv-tmp .git/refs .git/objects "$source_root"
					trap 'rm -rf "$task_root/.cuenv-cache" "$task_root/.cuenv-tmp" "$source_root"' EXIT
					export XDG_CACHE_HOME="$PWD/.cuenv-cache"
					export CUE_CACHE_DIR="$PWD/.cuenv-cache/cue"
					export TMPDIR="$PWD/.cuenv-tmp"
					export TMP="$TMPDIR"
					export TEMP="$TMPDIR"
					export GIT_CONFIG_NOSYSTEM=1
					export GIT_CONFIG_GLOBAL=/dev/null

					TAG=${TAG:-$(git describe --tags --abbrev=0 2>/dev/null || echo "")}
					if [ -z "$TAG" ]; then
						echo "Error: No git tag found"
						exit 1
					fi

					# Recreate the complete checked-out commit, including tracked
					# symlinks and contrib packages, then give CUE its clean tree.
					git archive --format=tar HEAD | tar -x -C "$source_root"
					git -C "$source_root" init --quiet
					git -C "$source_root" add --force -A
					git -C "$source_root" -c user.name=cuenv -c user.email=cuenv@localhost commit --quiet -m "CUE release source"
					cd "$source_root"
					cue mod publish "v$TAG"
					"""]
				inputs: [
					".git/HEAD",
					".git/objects/**",
					".git/refs/**",
					".git/packed-refs*",
				]
			}

			homebrew: schema.#Task & {
				// Publishing token and tag are explicit task environment inputs.
				hermetic: {passthrough: ["PATH"]}
				dependsOn: [_t.publish.github]
				env: {
					TAG: schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
					GH_TOKEN: schema.#OnePasswordRef & {ref: "op://cuenv-github/homebrew-tap/password"}
				}
				command: "bash"
				args: ["-c", """
					set -euo pipefail

					TAG=${TAG:-$(git describe --tags --abbrev=0 2>/dev/null || echo "")}
					if [ -z "$TAG" ]; then
						echo "Error: No git tag found"
						exit 1
					fi

					REPO="cuenv/cuenv"
					TAP_REPO="cuenv/homebrew-tap"
					DARWIN_ARM64_URL="https://github.com/${REPO}/releases/download/${TAG}/cuenv-darwin-arm64"
					LINUX_X64_URL="https://github.com/${REPO}/releases/download/${TAG}/cuenv-linux-x64"
					LINUX_ARM64_URL="https://github.com/${REPO}/releases/download/${TAG}/cuenv-linux-arm64"

					# Download and checksum
					mkdir -p .cuenv-tmp
					TMPDIR="$PWD/.cuenv-tmp"
					export TMPDIR
					task_tmpdir=$(mktemp -d)
					trap 'rm -rf "$task_tmpdir"' EXIT

					gh release download "$TAG" -R "$REPO" -p "cuenv-darwin-arm64" -D "$task_tmpdir"
					gh release download "$TAG" -R "$REPO" -p "cuenv-linux-x64" -D "$task_tmpdir"
					gh release download "$TAG" -R "$REPO" -p "cuenv-linux-arm64" -D "$task_tmpdir"

					DARWIN_SHA256=$(shasum -a 256 "$task_tmpdir/cuenv-darwin-arm64" | awk '{print $1}')
					LINUX_X64_SHA256=$(shasum -a 256 "$task_tmpdir/cuenv-linux-x64" | awk '{print $1}')
					LINUX_ARM64_SHA256=$(shasum -a 256 "$task_tmpdir/cuenv-linux-arm64" | awk '{print $1}')

					# Generate formula
					FORMULA=$(cat <<RUBY
					class Cuenv < Formula
					  desc "Modern application build toolchain with typed environments and CUE-powered task orchestration"
					  homepage "https://github.com/cuenv/cuenv"
					  version "${TAG}"
					  license "AGPL-3.0-or-later"

					  on_macos do
					    on_arm do
					      url "${DARWIN_ARM64_URL}"
					      sha256 "${DARWIN_SHA256}"
					    end
					  end

					  on_linux do
					    on_intel do
					      url "${LINUX_X64_URL}"
					      sha256 "${LINUX_X64_SHA256}"
					    end

					    on_arm do
					      url "${LINUX_ARM64_URL}"
					      sha256 "${LINUX_ARM64_SHA256}"
					    end
					  end

					  def install
					    binary = if OS.mac? && Hardware::CPU.arm?
					      "cuenv-darwin-arm64"
					    elsif OS.linux? && Hardware::CPU.intel?
					      "cuenv-linux-x64"
					    elsif OS.linux? && Hardware::CPU.arm?
					      "cuenv-linux-arm64"
					    else
					      odie "Unsupported platform"
					    end
					    bin.install binary => "cuenv"
					  end

					  test do
					    assert_match version.to_s, shell_output("#{bin}/cuenv --version")
					  end
					end
					RUBY
					)

					# Push to tap repo
					ENCODED=$(printf '%s' "$FORMULA" | base64 | tr -d '\n')
					EXISTING_SHA=$(gh api "repos/${TAP_REPO}/contents/Formula/cuenv.rb" --jq '.sha' 2>/dev/null || echo "")

					if [ -n "$EXISTING_SHA" ]; then
						gh api -X PUT "repos/${TAP_REPO}/contents/Formula/cuenv.rb" -f message="bump: cuenv ${TAG}" -f content="$ENCODED" -f sha="$EXISTING_SHA" -f branch="main"
					else
						gh api -X PUT "repos/${TAP_REPO}/contents/Formula/cuenv.rb" -f message="bump: cuenv ${TAG}" -f content="$ENCODED" -f branch="main"
					fi

					echo "Homebrew formula updated to ${TAG}"
					"""]
			}
		}

		// --- Experimental (LLM Evaluation) ---
		eval: {
			type: "group"

			let _inputs = ["llms.txt", "schema/**", "prompts/**"]

			"task-gen": schema.#Task & {
				command: "gh"
				args: ["models", "eval", "prompts/cuenv-task-generation.prompt.yml"]
				inputs: _inputs
			}

			"task-script": schema.#Task & {
				command: "gh"
				args: ["models", "eval", "prompts/cuenv-task-script-generation.prompt.yml"]
				inputs: _inputs
			}

			"task-script-embed": schema.#Task & {
				command: "gh"
				args: ["models", "eval", "prompts/cuenv-task-script-embed.prompt.yml"]
				inputs: _inputs
			}

			"env-gen": schema.#Task & {
				command: "gh"
				args: ["models", "eval", "prompts/cuenv-env-generation.prompt.yml"]
				inputs: _inputs
			}

			qa: schema.#Task & {
				command: "gh"
				args: ["models", "eval", "prompts/cuenv-question-answering.prompt.yml"]
				inputs: _inputs
			}
		}
	}
}
