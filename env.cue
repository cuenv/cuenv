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

// Tasks of the cuenv release. rscue is released from this repository too, under
// `rscue/<version>` tags, and publishing one must not publish cuenv.
#cuenvRelease: schema.#Task & {
	ci: github: if: "!startsWith(github.ref, 'refs/tags/rscue/')"
}

// A task that runs host tools (`bash`, `bun`, `gh`, ...) and so keeps `PATH`
// inside its hermetic environment. Nothing else leaks in.
#host: schema.#Task & {hermetic: {passthrough: ["PATH"]}}

// Caches the task's result, keyed on its declared inputs, command and
// environment. Only for tasks whose result is the exit status and the declared
// `outputs`: not for ones that leave a build directory behind, read live
// data (`audit`, `fuzz`, `bench`) or publish something.
#cached: schema.#Task & {cache: mode: "read-write"}

// Builds flake checks. `_checks` names them, `_system` picks the platform, so
// the Linux, macOS and ARM pipelines differ by one field.
#nixBuild: schema.#Task & {
	_system: string | *"x86_64-linux"
	_checks: [...string]
	command: "nix"
	args:    ["build", for check in _checks {".#checks.\(_system).\(check)"}, "-L", "--accept-flake-config"]
	inputs:  _flakeInputs
}

// Shared input patterns for Rust tasks
let _baseInputs = [
	"Cargo.toml",
	"Cargo.lock",
	"crates/**",
	// Tool configuration cargo, clippy and nextest read from the workspace
	// root. Left out, a task in its exec root runs without them (clippy
	// then lints tests with `unwrap_used` denied) and its cache key cannot see
	// them change.
	".cargo/config.toml",
	".config/nextest.toml",
	"clippy.toml",
]

// The files the flake builds from. flake.nix reads the same list, so a task
// that runs the flake in its exec root evaluates exactly the derivations a git
// checkout does: same store paths, same binary-cache hits. `flake-source-check`
// fails when the two drift.
_flakeSourceFiles: _ @embed(file="nix/source-files.json")

// The rustfmt settings the flake's formatting check uses (nix/rustfmt.json), so
// `cuenv fmt` formats the way that check expects.
_rustfmt: _ @embed(file="nix/rustfmt.json")

let _flakeInputs = list.Concat([
	["flake.nix", "flake.lock"],
	_flakeSourceFiles.files,
	_flakeSourceFiles.embeddedFiles,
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

	// The CI shell scripts run as tasks named `ci-<file>` (`ci-cache-hit-check`);
	// what a script adds beyond its file is declared under `scripts`.
	scriptDirs: "scripts/ci": prefix: "ci-"

	scripts: "ci-cache-hit-check": {
		description: "Fails when a second identical run of a cached task is not a hit"
		// Runs the cuenv on the host PATH against an empty cache directory.
		hermetic: false
		inputs: ["env.cue", "Cargo.toml", "scripts/ci/cache-hit-check.sh"]
	}

	// ============================================================================
	// Hooks & Formatters
	// ============================================================================

	hooks: {
		onEnter: nix: xNix.#NixFlake

		// Run by the git pre-push hook that `cuenv sync git-hooks` installs: the
		// checks CLAUDE.md asks for before a commit that do not need a build.
		prePush: {
			fmt: {
				command: "cuenv"
				args: ["fmt"]
				inputs: ["crates/**", "apps/**", "tools/**", "**/*.cue", "nix/rustfmt.json"]
			}
			"schema-docs": {
				command: "cuenv"
				args: ["task", "ci.schema-docs-check"]
				inputs: _schemaDocsInputs
			}
		}
	}

	formatters: rust: {edition: _rustfmt.edition, config: _rustfmt.config}

	// ============================================================================
	// Configuration
	// ============================================================================

	// Build cuenv from the checked-out repository flake in CI when the workflow itself
	// needs cuenv (for example sync-check and release orchestration).
	config: ci: cuenv: {source: "nix", version: "self"}

	// ============================================================================
	// Environment Variables
	// ============================================================================

	// A variable reaches the tasks that name it in their own `env`, and no
	// others. The production secrets exist only in the production environment.
	environments: production: {}

	vars: {
		CLOUDFLARE_ACCOUNT_ID: "0aeb879de8e3cdde5fb3d413025222ce"

		// Only the docs deploy and preview tasks pull the Cloudflare token.
		CLOUDFLARE_API_TOKEN: schema.#Scoped & {
			production: schema.#OnePasswordRef & {ref: "op://cuenv-github/cloudflare/password"}
		}
		// Publishes the VS Code extension; only `vscode.publish` pulls it.
		VSCE_PAT: schema.#Scoped & {
			production: schema.#OnePasswordRef & {ref: "op://cuenv-github/visual-studio-code/password"}
		}
	}

	// ============================================================================
	// Release
	// ============================================================================

	// GitHub release binaries are bare files named cuenv-<target>, uploaded by
	// `publish.github`. `cuenv release homebrew` writes the tap formula from them.
	release: {
		binary: "cuenv"
		// Pull requests run neither macOS nor ARM, so a release commit must
		// have passed these on main. `cuenv release check` reads them.
		requiredWorkflows: ["cuenv-ci", "cuenv-darwin", "cuenv-arm"]
		// Every crate shares one version, so `cuenv release prepare` writes the
		// whole `release: X.Y.Z` commit.
		packages: strategy: "fixed"
		backends: {
			github: {
				repo: "cuenv/cuenv"
				// Publish the CI-built binaries as they are, as cuenv-<target>.
				assets: "binary"
			}
			cue: module: "github.com/cuenv/cuenv"
			homebrew: {
				tap:      "cuenv/homebrew-tap"
				formula:  "cuenv"
				desc:     "Modern application build toolchain with typed environments and CUE-powered task orchestration"
				homepage: "https://github.com/cuenv/cuenv"
				license:  "AGPL-3.0-or-later"
				assets:   "binary"
			}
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
				paths:          [".cuenv/reports/"]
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
					_t.ci."release-rehearsal",
					_t.ci."cue-publish-rehearsal",
					_t.vscode.package,
					scripts["ci-cache-hit-check"],
					_t.ci."schema-docs-check",
					_t.ci."schema-compat",
					_t.ci."flake-source-check",
				]
			}

			// The `sync-check` pipeline for Tartan (code.rawkode.dev). The task builds
			// this checkout's cuenv and runs that pipeline with it (see
			// `tasks.tartan."sync-check"`).
			"tartan-sync-check": {
				providers: ["tartan"]
				when: {
					branch:      "main"
					pullRequest: true
				}
				tasks: [_t.tartan."sync-check"]
			}

			// Runs on GitHub and, as a native pipeline, on Tartan (code.rawkode.dev).
			// The checks are listed one by one, not as the `checks` group, because
			// the cuenv a Tartan runner starts is pinned and still fails a pipeline
			// task that is a group ("No tasks to execute"). A check added to
			// `checks` must be added here too.
			ci: {
				mode:      "expanded"
				providers: ["github", "tartan"]
				when: {
					branch:      "main"
					pullRequest: true
				}
				provider: github: permissions: "id-token": "write"
				tasks: [
					_t.checks.audit,
					_t.checks.bdd,
					_t.checks.clippy,
					_t.checks.cuetty,
					_t.checks.deny,
					_t.checks.doctest,
					_t.checks.fmt,
					_t.checks."infrastructure-e2e",
					_t.checks.nextest,
					_t.checks.quint,
					_t.checks.release,
				]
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
					{
						task: _t.darwin.release
						matrix: arch: ["darwin-arm64"]
					},
				]
			}

			// Builds and smoke-tests the flake package and runs the workspace tests
			// on real ARM hardware after merge. It is a required workflow of
			// `release check`, so a failing test on ARM holds up a release.
			arm: {
				mode: "expanded"
				when: {
					branch: "main"
					manual: true
				}
				provider: github: runner: "namespace-profile-cuenv-linux-arm64"
				tasks: [_t.arm.cuenv, _t.arm.nextest]
			}

			// Runs the release binary builds and publishes nothing:
			//   gh workflow run cuenv-release-dry-run.yml --ref <branch>
			"release-dry-run": {
				mode: "expanded"
				when: manual: true
				tasks: [
					{
						task: _t.cargo.build
						matrix: arch: ["linux-x64", "linux-arm64", "darwin-arm64"]
					},
					{
						task: _t.publish.verify
						artifacts: [{
							from:   "cargo.build"
							to:     "dist"
							filter: ""
						}]
					},
					{
						task: _t.publish."github-dry-run"
						artifacts: [{
							from:   "cargo.build"
							to:     "dist"
							filter: ""
						}]
					},
					_t.vscode.package,
				]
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
				annotations: "Docs preview": _t.docs.preview.captures.url
			}

			release: {
				environment: "production"
				// A second run never cancels a release that is part-way through
				// publishing: an upload cut off by the next run leaves a release
				// with some assets, and the retry has to reconcile them.
				concurrency: cancelInProgress: false
				when: {
					release: ["published"]
					manual: tag_name: {
						description: "Tag to release (e.g., 0.16.0)"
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
						task: _t.publish.verify
						artifacts: [{
							from:   "cargo.build"
							to:     "dist"
							filter: ""
						}]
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
					_t.vscode.publish,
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
				// The provider types of infrastructure/cuenv-dev are generated and
				// gitignored, so a fresh checkout restores them from cuenv.lock first.
				//
				// The pipeline's bootstrap runs a writing `cuenv sync ci` before this
				// task, so `cuenv sync --check` alone only sees what the bootstrap
				// just regenerated. The diff against the commit is what fails when a
				// committed generated file is stale.
				script: """
					#!/usr/bin/env bash
					set -euo pipefail
					cuenv sync infrastructure
					cuenv sync --check
					if ! git diff --exit-code --stat; then
						echo "generated files differ from the commit: run 'cuenv sync' and commit the result" >&2
						exit 1
					fi
					"""
				inputs: ["env.cue", "schema/**", "contrib/**", "cuenv.lock", ".github/**"]
			}

			// Rehearses a release on every pull request: reads the commits of this
			// change, picks the next version and lists the files `release prepare`
			// would write, without writing any. Plans an arbitrary version so it
			// keeps working between releases.
			"release-rehearsal": schema.#Task & {
				// Reads the checkout's git history.
				hermetic: false
				command:  "cuenv"
				args: ["release", "prepare", "--since", "HEAD~1", "--version", "99.99.99", "--dry-run"]
				inputs: ["env.cue", "Cargo.toml"]
			}

			// Rehearses the CUE module publish on every pull request with both
			// engines, the in-process one the release uses and the `cue` fallback,
			// and fails when their archives list different files.
			"cue-publish-rehearsal": schema.#Task & {
				// Reads the checkout's git history and the CUE registry.
				hermetic: false
				script: #"""
					#!/usr/bin/env bash
					set -euo pipefail
					rscue="$(cuenv release cue --engine rscue --version 1.99.99 --dry-run --files)"
					cue="$(cuenv release cue --engine cue --version 1.99.99 --dry-run --files)"
					printf '%s\n' "$rscue" | sed -n 1p
					diff <(printf '%s\n' "$rscue" | tail -n +2 | sort) <(printf '%s\n' "$cue" | tail -n +2 | sort) \
						|| { echo "the rscue and cue engines publish different files" >&2; exit 1; }
					"""#
				inputs: ["env.cue", "cue.mod/**"]
			}

			// The result of this task is its exit status and the `cargo --version`
			// of the project's runtime; `cache-hit-check` runs it twice.
			"cache-probe": schema.#Task & #cached & {
				command: "cargo"
				args:    ["--version"]
				inputs:  ["Cargo.toml"]
			}

			"schema-docs-check": schema.#Task & {
				// Checks schema coverage, docs, skills, and Quint specs against checkout files.
				hermetic: false
				command:  "bash"
				args:     ["scripts/check-schema-docs.sh"]
				inputs:   _schemaDocsInputs
			}

			// The flake's derivation paths as a task exec root sees them: only
			// the declared inputs, no git metadata.
			"flake-drv-paths": #host & {
				command: "bash"
				args:    ["scripts/flake-drv-paths.sh", "target/flake-drv-paths/exec-root.txt"]
				inputs:  list.Concat([_flakeInputs, ["scripts/flake-drv-paths.sh"]])
				outputs: ["target/flake-drv-paths/exec-root.txt"]
			}

			// Fails when a task that runs the flake would evaluate different
			// derivations than the checkout: a file the flake reads that is
			// missing from nix/source-files.json, or a source filter that
			// depends on the directory's surroundings. Either one silently
			// turns binary-cache hits into full rebuilds.
			"flake-source-check": schema.#Task & {
				// Evaluates the checkout itself, git metadata included.
				hermetic:  false
				dependsOn: [_t.ci."flake-drv-paths"]
				script:    _ @embed(file=scripts/ci/flake-source-check.sh,type=text)
				inputs:    [{task: "ci.flake-drv-paths"}, "scripts/flake-drv-paths.sh", "scripts/ci/flake-source-check.sh"]
			}

			// Evaluates every example and tests/schema-compat fixture as a
			// consumer module at language v0.18.0. Installs configured
			// CUE releases with `go install`.
			"schema-compat": #host & #cached & {
				command: "bash"
				args:    ["scripts/check-schema-compat.sh"]
				inputs: [
					"scripts/check-schema-compat.sh",
					"*.cue",
					"cue.mod/**",
					"schema/**",
					"contrib/**",
					"examples/**",
					"infrastructure/**",
					"docs/src/showcase/**",
					"tests/schema-compat/**",
					// The script runs `cuenv sync scripts` and compares against the
					// published module, so a change to the evaluator or the release
					// backend that selects its files must not hit a stale cache.
					"Cargo.toml",
					"Cargo.lock",
					"crates/**",
				]
			}
		}

		// --- CI Check (flake-owned lint, tests, security) ---
		// Every flake check in one `nix flake check`; `checks.*` runs them one per task.
		"flake-check": schema.#Task & {
			command: "nix"
			args:    ["flake", "check", "-L", "--accept-flake-config"]
			inputs:  _flakeInputs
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
			audit: #nixBuild & {_checks: ["cuenv-audit"]}

			bdd: #nixBuild & {_checks: ["cuenv-bdd"]}

			// The parameter-style check enforces the no-bool / at-most-three
			// parameter rule; it shares the clippy runner.
			clippy: #nixBuild & {_checks: ["cuenv-clippy", "cuenv-rust-parameter-style"]}

			deny: #nixBuild & {_checks: ["cuenv-deny"]}

			fmt: #nixBuild & {_checks: ["cuenv-fmt"]}

			doctest: #nixBuild & {_checks: ["cuenv-doctest"]}

			// Runs the ignored infrastructure suites against sqld and real/fake
			// Terraform providers inside the Nix sandbox. The suite is built from
			// the fake provider and numeric-interop checks, so naming them here
			// costs nothing and keeps them covered if that ever changes.
			"infrastructure-e2e": #nixBuild & {_checks: ["cuenv-infrastructure-e2e", "cuenv-fake-terraform-provider", "cuenv-numeric-interop"]}

			// cuetty is a separate Cargo workspace that links cuengine, so a
			// release that misses `apps/cuetty/Cargo.lock` fails here. Its four
			// checks share one job, so a pull request takes one runner, not four.
			cuetty: #nixBuild & {_checks: ["cuetty", "cuetty-test", "cuetty-clippy", "cuetty-fmt"]}

			nextest: #nixBuild & {_checks: ["cuenv-nextest"]}

			// Model-checks the Quint specs in specs/quint with TLC.
			quint: #nixBuild & {_checks: ["cuenv-quint-specs"]}

			// Builds the portable Linux release binaries and runs `cuenv release
			// verify` on them, so a change that breaks them or ties them to
			// /nix/store fails the pull request, and so Cachix holds their
			// dependency derivations before the first release needs them.
			release: #nixBuild & {_checks: ["cuenv-release-linux-x64", "cuenv-release-linux-arm64"]}
		}

		// The same flake checks built for aarch64-darwin. They run on the macOS
		// runner only (see the `darwin` pipeline), so platform-specific code paths
		// (process handling, file systems) are compiled and tested on macOS for
		// every push to main, not only at release time.
		darwin: {
			type: "group"

			clippy: #nixBuild & {
				_system: "aarch64-darwin"
				_checks: ["cuenv-clippy"]
			}

			nextest: #nixBuild & {
				_system: "aarch64-darwin"
				_checks: ["cuenv-nextest"]
			}

			// Builds the macOS release binary from the flake's own build and
			// refuses one that loads from /nix/store or targets above macOS 11.
			release: #nixBuild & {
				_system: "aarch64-darwin"
				_checks: ["cuenv-release-darwin-arm64"]
			}
		}

		// The flake package built for aarch64-linux. It runs on the ARM runner
		// only (see the `arm` pipeline).
		arm: {
			type: "group"

			cuenv: #nixBuild & {
				_system: "aarch64-linux"
				_checks: ["cuenv"]
			}

			// The workspace tests, on the platform that ships.
			nextest: #nixBuild & {
				_system: "aarch64-linux"
				_checks: ["cuenv-nextest"]
			}
		}

		// --- Linting ---
		lint: #cargo & #cached & {
			args:      ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]
			inputs:    _baseInputs
			dependsOn: [cargo.compile]
		}

		// --- Testing ---
		tests: {
			type:      "group"
			dependsOn: [cargo.compile]

			unit: #cargo & #cached & {
				args:   ["nextest", "run", "--workspace", "--all-features"]
				inputs: list.Concat([_baseInputs, ["_tests/**", "examples/**", "schema/**", "cue.mod/**", ".agents/skills/**"]])
			}

			doc: #cargo & #cached & {
				args:   ["test", "--doc", "--workspace"]
				inputs: _baseInputs
			}

			bdd: #cargo & #cached & {
				args:    ["test", "--test", "bdd"]
				inputs:  list.Concat([_baseInputs, ["_tests/**", "schema/**", "cue.mod/**"]])
				outputs: [".test"]
			}
		}

		// --- Tartan ---
		tartan: {
			type: "group"

			// Runs the `sync-check` pipeline with a cuenv built from this checkout.
			// On GitHub the workflow builds that cuenv and puts it on PATH
			// (`ci.cuenv.version: "self"`). A Tartan runner starts the cuenv its
			// project pinned, and that one cannot run the pipeline's tasks: they
			// rehearse the release and check the schema of this commit, so they need
			// the commit's own cuenv. `nix build` is a no-op for a cuenv that Cachix
			// or an earlier run holds, so only the first run of a commit pays for it.
			"sync-check": schema.#Task & {
				// Builds with the host's Nix and runs tasks that read the git history.
				hermetic: false
				script: """
					#!/usr/bin/env bash
					set -euo pipefail
					# `ci.release-rehearsal` reads the parent of the checked-out commit,
					# which a shallow checkout lacks.
					if [ "$(git rev-parse --is-shallow-repository)" = "true" ]; then
						git fetch --quiet --deepen=1 \
							|| echo "could not deepen the shallow checkout; ci.release-rehearsal will fail" >&2
					fi
					out="$(nix build .#cuenv --no-link --print-out-paths --accept-flake-config)"
					export PATH="$out/bin:$PATH"
					cuenv version
					exec cuenv ci --pipeline sync-check --all
					"""
				inputs: ["env.cue", "Cargo.toml", "Cargo.lock", "flake.nix", "flake.lock", "crates/**", "schema/**", "contrib/**", "cuenv.lock"]
			}
		}

		// --- Security & Quality ---
		security: {
			type: "group"

			deny: #cargo & #cached & {
				args:   ["deny", "check", "bans", "licenses"]
				inputs: list.Concat([_baseInputs, ["deny.toml"]])
			}

			audit: schema.#Task & {
				script: _ @embed(file=scripts/ci/advisories.sh,type=text)
				inputs: list.Concat([_baseInputs, [".cargo/audit.toml", "scripts/ci/advisories.sh"]])
			}
		}

		// --- Fuzzing ---
		// Coverage-guided fuzzing of the parsers and redaction (`tools/fuzz/`). It
		// needs a nightly toolchain and sanitizer flags, so it never runs on
		// pull requests: the `fuzz` pipeline runs it nightly and on demand.
		// The property tests in the workspace cover the same code on every PR.
		fuzz: schema.#Task & {
			script: _ @embed(file=scripts/ci/fuzz.sh,type=text)
			inputs: [
				"Cargo.toml",
				"Cargo.lock",
				"crates/**",
				"tools/fuzz/**",
				"scripts/ci/fuzz.sh",
			]
		}

		sbom: #cargo & #cached & {
			args:    ["cyclonedx", "--override-filename", "sbom.json"]
			inputs:  _baseInputs
			outputs: ["sbom.json"]
		}

		coverage: #cargo & #cached & {
			args:    ["llvm-cov", "nextest", "--workspace", "--all-features", "--lcov", "--output-path", "lcov.info"]
			inputs:  list.Concat([_baseInputs, ["_tests/**", "examples/**", "schema/**", "cue.mod/**", ".agents/skills/**"]])
			outputs: ["lcov.info"]
			labels:  ["coverage"]
		}

		// --- Benchmarks ---
		bench: #cargo & {
			args:   ["bench", "--workspace", "--no-fail-fast"]
			inputs: _baseInputs
		}

		// --- Documentation ---
		docs: {
			type: "group"

			// What `bun install` and `wrangler` need: the lockfile, the
			// workspace manifests and, for the Worker, its config.
			let _bunInputs = [
				"package.json",
				"bun.lock",
				"integrations/*/package.json",
			]
			let _workerInputs = list.Concat([_bunInputs, ["docs/package.json", "docs/wrangler.jsonc"]])

			build: #host & #cached & #cuenvRelease & {
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					bun install --frozen-lockfile
					cd docs
					bun run build
					"""]
				inputs:  list.Concat([_bunInputs, ["docs/**"]])
				outputs: ["docs/dist"]
			}

			deploy: #host & #cuenvRelease & {
				// The task output carries docs/dist; this adds Wrangler's config.
				env: {
					CLOUDFLARE_ACCOUNT_ID: vars.CLOUDFLARE_ACCOUNT_ID
					CLOUDFLARE_API_TOKEN:  vars.CLOUDFLARE_API_TOKEN
				}
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					bun install --frozen-lockfile
					cd docs
					bunx --no-install wrangler deploy
					"""]
				dependsOn: [_t.docs.build]
				inputs:    list.Concat([[{task: "docs.build"}], _workerInputs])
			}

			preview: #host & {
				// Uploads docs/dist as the `pr-<number>` Preview of the Worker and
				// prints its URL for the `url` capture. Requires wrangler 4.135+.
				env: {
					REF:                   schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
					CLOUDFLARE_ACCOUNT_ID: vars.CLOUDFLARE_ACCOUNT_ID
					CLOUDFLARE_API_TOKEN:  vars.CLOUDFLARE_API_TOKEN
				}
				captures: url: pattern: "(?m)^Docs preview: (https://\\S+)$"
				command:   "bash"
				args:      ["scripts/ci/docs-preview.sh"]
				dependsOn: [_t.docs.build]
				inputs:    list.Concat([[{task: "docs.build"}], _workerInputs, ["scripts/ci/docs-preview.sh"]])
			}
		}

		// --- Build & Release ---
		cargo: {
			type: "group"

			compile: #cargo & {
				args:   ["build", "--workspace", "--all-targets", "--all-features"]
				inputs: _baseInputs
			}

			// GitHub release binaries use their own portable toolchain. The
			// public flake package is the Nix-native CLI.
			build: #host & #cuenvRelease & {
				// Needs nothing from cuenv, so release jobs don't wait for a build
				// of it, and the jobs producing release binaries hold no 1Password token.
				ci: github: execution: "direct"
				env: CUENV_ARCH: schema.#EnvPassthrough & {name: "CUENV_ARCH"}
				command: "nix"
				args:    ["develop", "--accept-flake-config", "--no-write-lock-file", "--file", ".github/release-tools.nix", "--command", "bash", ".github/scripts/release-build.sh"]
				inputs:  list.Concat([_flakeInputs, [".github/release-tools.nix", ".github/scripts/release-build.sh"]])
				outputs: ["target/release/cuenv"]
			}

			quick: #cargo & {
				args:   ["build", "--workspace", "--all-features", "--profile", "quick"]
				inputs: _baseInputs
			}

			install: #cargo & {
				args:   ["install", "--path", "./crates/cuenv"]
				inputs: _baseInputs
			}
		}

		cross: {
			type: "group"

			linux: #host & {
				command: "nix"
				args:    ["build", ".#cuenv", "-L", "--accept-flake-config"]
				inputs:  _flakeInputs
				outputs: ["result/bin/cuenv"]
			}
		}

		// --- Releasing ---
		// `cuenv task release.prepare -- --version 0.83.0` writes the release
		// commit; `cuenv task release.check` gates the tag command.
		release: {
			type: "group"

			prepare: schema.#Task & {
				hermetic: false
				command:  "cuenv"
				args:     ["release", "prepare"]
			}

			check: schema.#Task & {
				hermetic: false
				command:  "cuenv"
				args:     ["release", "check"]
			}
		}

		// --- Publishing ---
		publish: {
			type: "group"

			// Refuses a release binary that links outside the system, such as into
			// /nix/store, before anything is uploaded.
			verify: schema.#Task & {
				hermetic: false
				command:  "cuenv"
				args: ["release", "verify", "dist/linux-x64/cuenv", "dist/linux-arm64/cuenv", "dist/darwin-arm64/cuenv"]
				inputs: ["dist/*/cuenv"]
			}

			// Uploads each verified binary as `cuenv-<target>` with its `.sha256`
			// through the GitHub release backend (`assets: "binary"`), the same
			// code `github-dry-run` rehearses. `scripts/ci/publish-github.sh` stays
			// until one real release has gone through this task.
			github: #cuenvRelease & {
				ci: github: permissions: contents: "write"
				// Reads dist/ and release.backends.github, and calls the GitHub API.
				hermetic:  false
				dependsOn: [_t.publish.verify]
				env: {
					TAG:          schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
					GITHUB_TOKEN: schema.#EnvPassthrough & {name: "GITHUB_TOKEN"}
				}
				script: """
					#!/usr/bin/env bash
					set -euo pipefail
					cuenv release binaries --publish-only --backend github --version "$TAG"
					"""
				inputs: ["dist/*/cuenv"]
			}

			// Everything `github` does except the upload, with no token: lists the
			// assets it would upload for a release that does not exist.
			"github-dry-run": schema.#Task & {
				hermetic:  false
				dependsOn: [_t.publish.verify]
				command:   "cuenv"
				args: ["release", "binaries", "--publish-only", "--backend", "github", "--dry-run", "--version", "0.99.99"]
				inputs: ["dist/*/cuenv"]
			}

			cue: #cuenvRelease & {
				// CUE's git source publishes the complete tracked module tree.
				// Publishing uses the caller's CUE auth configuration under HOME.
				hermetic: false
				env: TAG: schema.#EnvPassthrough & {name: "GITHUB_REF_NAME"}
				command: "bash"
				args:    ["scripts/ci/publish-cue.sh"]
				inputs: [
					"scripts/ci/publish-cue.sh",
					".git/HEAD",
					".git/objects/**",
					".git/refs/**",
					".git/packed-refs*",
				]
			}

			// Reads release.backends.homebrew from env.cue and the binaries that
			// publish.github uploaded, so it runs in the workspace with network access.
			homebrew: #cuenvRelease & {
				hermetic:  false
				dependsOn: [_t.publish.github]
				env: HOMEBREW_TAP_TOKEN: schema.#OnePasswordRef & {ref: "op://cuenv-github/homebrew-tap/password"}
				command: "cuenv"
				args:    ["release", "homebrew"]
			}
		}

		// --- VS Code extension ---
		// The extension in integrations/vscode is published to the VS Code
		// Marketplace with each cuenv release, at the release's version.
		vscode: {
			type: "group"

			// `bun install` reads every workspace manifest of the root
			// package.json, the docs one included.
			let _inputs = [
				"package.json",
				"bun.lock",
				"docs/package.json",
				"integrations/*/package.json",
				"integrations/vscode/**",
				"Cargo.toml",
			]

			// Type-checks and tests the extension, then packages it as
			// dist/vscode/cuenv-vscode-<version>.vsix, where <version> is the
			// workspace version. Publishes nothing, so pull requests and the
			// release dry run rehearse the whole path.
			package: #host & #cuenvRelease & {
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					version=$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)
					bun install --frozen-lockfile
					cd integrations/vscode
					bun run test
					bun run bundle
					mkdir -p ../../dist/vscode
					bunx --bun vsce package "$version" --no-git-tag-version --no-update-package-json \\
						--allow-missing-repository --no-dependencies --skip-license \\
						--out "../../dist/vscode/cuenv-vscode-$version.vsix"
					"""]
				inputs:  _inputs
				outputs: ["dist/vscode"]
			}

			// Uploads the packaged .vsix to the Marketplace. `--skip-duplicate`
			// makes a re-run of a release that already published it succeed.
			publish: #host & #cuenvRelease & {
				dependsOn: [_t.vscode.package]
				// vsce reads the token from VSCE_PAT, which the production
				// environment hands to this task only.
				env: VSCE_PAT: vars.VSCE_PAT
				command: "bash"
				args: ["-c", """
					set -euo pipefail
					bun install --frozen-lockfile
					cd integrations/vscode
					bunx --bun vsce publish --packagePath ../../dist/vscode/*.vsix --skip-duplicate
					"""]
				inputs: list.Concat([_inputs, [{task: "vscode.package"}]])
			}
		}

		// --- Experimental (LLM Evaluation) ---
		eval: {
			type: "group"

			let _inputs = ["llms.txt", "schema/**", "prompts/**"]

			for name, prompt in {
				"task-gen":          "cuenv-task-generation"
				"task-script":       "cuenv-task-script-generation"
				"task-script-embed": "cuenv-task-script-embed"
				"env-gen":           "cuenv-env-generation"
				qa:                  "cuenv-question-answering"
			} {
				(name): schema.#Task & {
					command: "gh"
					args:    ["models", "eval", "prompts/\(prompt).prompt.yml"]
					inputs:  _inputs
				}
			}
		}
	}

	// ============================================================================
	// Services
	// ============================================================================

	services: {
		// `cuenv up docs` starts the documentation site's dev server and returns
		// once it answers on http://127.0.0.1:4321/; `cuenv down` stops it.
		docs: schema.#Service & {
			description: "Documentation site dev server (Astro)"
			entrypoint: schema.#Command & {
				command: "bash"
				args: ["-c", "set -euo pipefail; bun install --frozen-lockfile; cd docs; exec bun run dev --host 127.0.0.1 --port 4321"]
			}
			ports: [{port: 4321}]
			readiness: {
				kind:    "http"
				url:     "http://127.0.0.1:4321/"
				timeout: "180s"
			}
			shutdown: {timeout: "5s"}
		}
	}
}
