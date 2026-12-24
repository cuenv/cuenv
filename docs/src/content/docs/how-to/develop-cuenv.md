---
title: Development
description: Development workflow and best practices for cuenv
---

This guide covers the development workflow for contributing to cuenv itself.

## Prerequisites

- **Rust** 1.100.0+ via [rustup](https://rustup.rs/)
- **Nix** (recommended) for reproducible development environment
- **Git** for version control

## Development Setup

### Using Nix (Recommended)

The easiest way to get a complete development environment:

```bash
# Clone the repository
jj git clone https://github.com/cuenv/cuenv
cd cuenv

# Enter the development shell
nix develop

# Or use direnv for automatic loading
direnv allow
```

The Nix shell provides:

- Rust toolchain with clippy, rustfmt, and rust-analyzer
- All required system dependencies
- Development tools (treefmt, cargo-nextest, etc.)

### Linker

On Linux the Nix shell links through [Wild](https://github.com/wild-linker/wild)
(`clang --ld-path=wild`). On this repository's debug binary Wild links in about
0.45 s where rust-lld, the Rust default on x86-64 Linux, takes about 1.0 s and
mold 3.0 about 0.85 s. A cold `cargo build -p cuenv` takes minutes, so the gain
shows in edit-and-test loops and in the many test binaries, not in a cold build.

The Nix test checks (`cuenv-nextest`, the BDD and doc-test checks, and the
infrastructure end-to-end check) also link with Wild on Linux, through
`useWildLinker` and `-C linker-features=-lld`. Release builds keep their own
linkers: the Linux binaries are static musl executables linked by the musl
cross compiler, and macOS uses Apple's linker, which Wild does not support. To fall back to the Rust default in
a shell, `unset CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS`
(use the `AARCH64` names on ARM).

### Manual Setup

If not using Nix:

```bash
# Install Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup component add clippy rustfmt

# Install Go
# Download from https://go.dev/dl/

# Clone and build
jj git clone https://github.com/cuenv/cuenv
cd cuenv
cuenv task build
```

## Project Structure

```
cuenv/
├── crates/
│   ├── cuengine/           # CUE evaluation for cuenv, on rscue
│   │   ├── src/            # Rust source
│   │   └── tests/
│   ├── rscue/              # Rust CUE evaluator (parser, loader, evaluator, export)
│   ├── cuenv-core/         # Core types and utilities
│   ├── cuenv/              # CLI application
│   ├── cuenv-workspaces/   # Workspace management
│   ├── cuenv-events/       # Event system
│   ├── cuenv-ci/           # CI pipeline support
│   └── cuenv-release/      # Release management
├── schema/                 # CUE schema definitions
├── integrations/           # Editor integrations (VSCode, Orca)
├── examples/              # Example configurations
├── docs/                   # Documentation (Astro/Nimbus)
├── _tests/                 # Integration tests
└── flake.nix              # Nix development environment
```

## Project automation (this repo)

This repository defines its own tasks in `env.cue`. Run `cuenv task` to list them. The common ones:

```bash
cuenv fmt --fix                 # format
cuenv task lint                 # clippy with -D warnings
cuenv task tests.unit           # nextest
cuenv task cargo.compile        # build the workspace
cuenv task coverage
cuenv task flake-check          # the whole `nix flake check`
cuenv task checks.clippy        # one flake check per task: checks.*
```

How `env.cue` is organised:

- `#nixBuild` builds flake checks (`_checks` lists them, `_system` picks the
  platform), so `checks.*`, `darwin.*` and `arm.*` are one line each.
- `#host` marks a task that runs host tools such as `bash`, `bun` and `gh` and
  keeps `PATH` in its hermetic environment.
- `#cached` turns on the task cache for a task whose result is its exit status
  and its declared `outputs`: `lint`, the `tests.*` tasks, `security.deny`,
  `sbom`, `coverage`, `docs.build` and `ci.schema-compat`. Tasks that leave a
  build directory behind (`cargo.compile`), read live data (`security.audit`,
  `fuzz`, `bench`) or publish are not cached. List every file a cached task
  reads under `inputs`, including tool configuration such as `clippy.toml`: in
  its exec root a task sees only what it declares, and the cache key covers
  only that: with the cache on, `ci.schema-docs-check` (it reads files across the
  whole repository) and `ci.flake-drv-paths` failed in their exec roots for
  want of declared inputs, so they stay uncached until those are complete. `ci.cache-hit-check` runs a cached task twice in the `sync-check`
  pipeline and fails unless the second run hits.
- `cuenv up docs` starts the documentation site's dev server (`services.docs`) and
  returns once it answers on `http://127.0.0.1:4321/`; `cuenv down` stops it.
- `infrastructure/cuenv-dev` manages cuenv.dev's Workers custom domain with cuenv's own
  infrastructure engine (`cuenv i plan -p infrastructure/cuenv-dev --package cuenvdev`).
  State lives in the shared `cuenv-state` R2 bucket, the same one Rawkode Academy uses,
  under `github.com/cuenv/cuenv/`. The site's code is still deployed by `docs.deploy`;
  the apex's proxied AAAA record belongs to the custom domain, so it is not declared.
  Adopt the existing domain once with
  `cuenv i import cloudflare_workers_custom_domain.domain <id> -p infrastructure/cuenv-dev --package cuenvdev`
  (the id is in the comment of `infrastructure.cue`). An import takes the resource's
  address, its type and its name in `resources`, and the project's `--package`.
- `infrastructure/github` manages GitHub's side of this repository now that it lives on
  Tartan (`https://code.rawkode.dev/cuenv/monorepo`). GitHub keeps a read-only copy that
  Tartan's Mirrors extension pushes `main` and its tags to; Actions still build and release
  from it. The project turns issues off, sets a description that says where the code lives,
  adds the mirror's deploy key and pins every other repository setting to its current value.
  State is in the same `cuenv-state` bucket, and the provider token is your own
  `gh auth token`. Only plan, apply and import may read that token (`allowInfrastructure`),
  and the provider runs with `providerEnvironment: "isolated"` and `GH_PATH` pointing at a
  program that does not exist. That matters because the GitHub provider signs in by itself
  when it has no token: it runs `gh auth token`, and `gh` answers from `GH_TOKEN`,
  `GITHUB_TOKEN` or the login stored under `HOME`; it also reads `GITHUB_APP_*`. So a bare
  token policy does not stop `cuenv i destroy`; the isolated environment and `GH_PATH` do
  (checked against provider 6.13.0 and a stand-in GitHub API, never the real repository).
  Without them a `destroy` run before the first apply would delete the repository, because
  the provider cannot read `archive_on_destroy` back and so an imported record lacks it; the
  resource sets it so that a deliberate teardown after the first apply archives instead
  (GitHub's API cannot unarchive). To tear the repository down on purpose, add `destroy` to
  the token policy and remove `GH_PATH`, and only after the first apply. The mirror's
  public key comes from Tartan (the mirror named `github`, in the repository's Settings
  there) through
  `TARTAN_MIRROR_PUBLIC_KEY`, read by a command that fails when it is empty or not an SSH
  public key. A deleted and recreated repository, an uninstalled Mirrors extension or a
  renamed mirror makes a new key; a rename or move of the repository keeps it. The Tartan
  repository path is one line in `infrastructure.cue`. The order is: import the issues to
  Tartan, adopt the repository with
  `cuenv i import github_repository.repository cuenv -p infrastructure/github --package cuenvgithub`,
  read the plan, apply (the key first, then the repository), let Tartan push a commit to
  GitHub, and last run `TARTAN_MIRRORED_COMMIT=<sha> cuenv task pulls.disable`, which
  refuses unless that commit is on GitHub's `main`. The GitHub provider cannot turn pull
  requests off yet (integrations/terraform-provider-github#3198), which is why that is a
  task; `cuenv task pulls.check` fails while they are still on. Do not apply any of it until
  Tartan's `main` has caught up with GitHub's `main`, so the fast-forward mirror can push.
- `hooks.prePush` runs `cuenv fmt` and `ci.schema-docs-check` before every push. Install
  the git hook once with `cuenv sync git-hooks` (cuenv 0.83.0 or later; earlier
  versions generated a hook that never ran the declared hooks). A failing hook aborts the push.
- Scripts longer than a few lines live in `scripts/ci/` and are embedded with
  `@embed` (inline tasks) or run by path (`bash`-command tasks, which list the
  file in `inputs`). Do not paste long shell into CUE strings. A file that
  `env.cue` embeds must also be listed under `embeddedFiles` in
  `nix/source-files.json`; the flake checks and cuetty's tests evaluate
  `env.cue` from that source set.
- After changing pipelines or task inputs, run `cuenv sync ci` and commit the
  generated workflows. `cuenv sync ci --check` fails when they drift.

## Running cuenv from source

```bash
# List tasks in this repo's env.cue
cargo run -p cuenv -- task

# Evaluate a fixture
cargo run -p cuenv -- env print --path ./examples/env-basic
```

## Working on specific crates

You can still work at the Cargo level when you need to:

```bash
cargo build -p cuengine
cargo test -p cuenv-core
```

## Formal specs (Quint)

`specs/quint` holds [Quint](https://quint-lang.org) models of protocols
whose bugs only show up under concurrency, lost responses and partial
failures:

- `object_state_cas.qnt`: the object-store state backend's lock and
  compare-and-swap writes
  (`crates/infrastructure/src/state/object/store/object_state_store.rs`), and
  the CLI's release retry (`crates/cuenv/src/commands/infrastructure/lock.rs`).
- `hook_runs.qnt`: hook runs in one directory across processes: reservation,
  worker, hook child, cancellation, publish and operator recovery
  (`crates/hooks/src/state/coordinator.rs`, `crates/cuenv/src/hook_supervisor.rs`).
- `infrastructure_changes.qnt`: provider changes whose outcome the state may
  not learn: in-flight markers, unrecorded-change files and `state recover`
  (`crates/infrastructure/src/engine/infrastructure_engine.rs`,
  `crates/infrastructure/src/unrecorded.rs`).
- `apply_batches.qnt`: an apply that runs independent operations at once and
  writes their state together: batch rules, marker before call, record and
  marker removal in one write, group commit with a lost answer
  (`crates/infrastructure/src/engine/infrastructure_engine.rs`,
  `crates/infrastructure/src/state/object/store/object_state_store.rs`).
- `state_migration.qnt`: `state migrate` forward, rollback and copy-back
  (`crates/cuenv/src/commands/infrastructure/migrate.rs`,
  `crates/infrastructure/src/state/object/store/legacy_migration.rs`).
- `sql_state_store.qnt`: the SQL state backends (Turso, D1): lock row,
  fenced writes, retried statements and the CLI's release retry
  (`crates/infrastructure/src/state/sql/implementation.rs`).
- `cache_maintenance.qnt`: local cache `gc`, `prune` and `verify --repair`
  against concurrent tasks (`crates/cas/src/maintenance.rs`).
- `service_session.qnt`: ownership of a `cuenv up` session across racing
  controllers, crashes and PID reuse (`crates/services/src/session.rs`).
- `vcs_sync.qnt`: `cuenv sync vcs` interrupted between install and the
  lockfile save (`crates/cuenv/src/commands/sync/providers/vcs/`).
- `task_cache.qnt`: the layered task cache, local and remote CAS and action
  cache (`crates/cas`, `crates/cas-remote`, `crates/task-exec/src/cache.rs`).

CI runs `checks.quint`, which builds the flake check `cuenv-quint-specs`. TLC
explores every reachable state of each model's finite instance (about a
million distinct states each, about a minute in all) and fails on a violated invariant:

```bash
nix build .#checks.x86_64-linux.cuenv-quint-specs -L --accept-flake-config
```

The models are written by hand from the code. CI proves the model, not the
Rust: when you change one of those protocols, change its model in the same
pull request and keep the invariant list in `flake.nix` in step. Each model
has mutation switches (constants at the top) that turn off one mechanism, so
you can confirm an invariant still catches the bug it exists for.

`scripts/check-quint-specs.sh` (part of `cuenv task ci.schema-docs-check`)
fails when a spec has no row in `specs/quint/README.md`, when the flake check
does not run it or an invariant the README promises, or when a source file the
README names no longer exists. Set `QUINT_DRIFT_BASE=origin/main` to also list
modelled files a branch changed without touching their spec.

## Working with CUE evaluation

cuenv evaluates CUE in process on rscue, the Rust CUE evaluator in `crates/rscue`.
There is no Go toolchain and no foreign function interface. `crates/cuengine` is the
layer cuenv talks to: it loads a module, evaluates each instance, and returns the JSON
together with field source positions and reference provenance.

### Where things live

- `crates/rscue/*`: the evaluator. It has its own version line and follows the same lints as the rest of the workspace.
- `crates/cuengine/src/native/`: module evaluation, `meta` (field source positions), `refs` (reference provenance), `unify` (value-level unify and `_name` injection) and `failures` (diagnostics for instances that do not load).
- `crates/cuengine/src/module.rs`: options, results and the public entry points.

### Development tips

1. **Plain CUE stays the contract**: every cuenv project must evaluate with plain `cue export` and `cue eval`. The `cue` CLI is only a test oracle.
2. **Positions and references**: consumers read definition positions through `FieldMeta`; `rscue-evaluator` computes them in `graph.rs` (`annotate_origins`).
3. **Differential checks**: compare `cuenv task --path <dir> --package examples` output against `cue export` when touching evaluation.

### Changing the evaluator

1. Make the change in `crates/rscue/*` and add a test next to it.
2. Expose what cuengine needs from `rscue-evaluator` (`FieldInfo`, `EvalOptions`) rather than parsing text.
3. Run `cargo test -p cuengine` and the CLI smoke tests under `examples/`.

## Documentation

### Building Docs

```bash
cd docs

# Install dependencies
bun install

# Development server
bun run dev

# Build for production
bun run build
```

### Writing Documentation

- Documentation uses [Nimbus](https://nimbus-docs.com/) on [Astro](https://astro.build/)
- Source files in `docs/src/content/docs/`
- Use `.mdx` for pages with components or `:::note` admonitions; plain `.md`
  renders neither
- Run `bun run check` in `docs/` to catch broken internal links and frontmatter errors
- Test code examples before documenting

## Debugging

### Verbose Logging

```bash
# Enable debug logging
RUST_LOG=debug cargo run -- task build

# Trace level for evaluation debugging
RUST_LOG=cuengine=trace cargo run -- env print
```

### GDB/LLDB

```bash
# Build with debug symbols
cargo build

# Debug with lldb
lldb target/debug/cuenv
```

### Common Issues

**Evaluation differs from `cue export`:**

- Run `cue export` in the same directory and diff the JSON.
- Set `CUENV_EVAL_TIMEOUT` if a large module needs more than the default 60 seconds.
- Enable trace logging with `RUST_LOG=cuengine=trace`.

## Release Process

The flake's Linux release outputs are static musl executables built with plain
cargo and nixpkgs' musl cross compilers (`pkgsCross.musl64` and
`pkgsCross.aarch64-multiplatform-musl`). They need no zig, no ELF interpreter
and no glibc, so they run on any Linux of the right architecture. The cuenv
binary uses mimalloc, because musl's own allocator is markedly slower on large
CUE evaluations. The flake's `cuenv` package is built separately with Nix's
native toolchain and runtime dependencies.

`linux-arm64` artifacts are cross-compiled on x86_64 Linux, where the release
script runs its smoke test under `qemu-aarch64`; a static binary needs no
loader. The flake output also builds on an ARM Linux host. To run the script's builds in CI
without publishing, use the `cuenv-release-dry-run` workflow.

No workflow opens a release PR or runs `cuenv release version` or `publish`;
a person runs `cuenv release prepare` and `cuenv release check`.

Portable release builds use [cargo-auditable](https://github.com/rust-secure-code/cargo-auditable)
to embed the Rust dependency graph in each executable. Inspect a downloaded
binary with `rust-audit-info ./cuenv-linux-x64 | jq .packages`. The install
checks read the final binary on each platform and fail if they cannot find
the cuenv root package and its rscue evaluator. This works for cross builds
without executing the target binary.

The flake exposes the Linux release binaries as `packages.<system>.release-linux-x64`
and `release-linux-arm64`, and as the checks `cuenv-release-linux-x64` and
`cuenv-release-linux-arm64`. They are static musl binaries with no loader
and no shared libraries, and their install check runs `cuenv release verify`, so
a change that ties a release binary to `/nix/store` fails the pull request. The
`ci` pipeline builds both checks on every pull request. Each target compiles
its dependencies in a separate crane derivation built from the version-pinned
stand-in workspace, so Cachix serves them across releases and a release only
recompiles the workspace crates.

The macOS binary is the macOS 11 build of the CLI, re-linked against the
system `libiconv` and signed again, exposed as `packages.aarch64-darwin.release-darwin-arm64`
and the check `cuenv-release-darwin-arm64`. Its build refuses a binary that loads
from `/nix/store` or targets above macOS 11. The `darwin` pipeline builds that
check after merge and on demand.

The `cuenv-release` workflow builds every binary with these outputs:
`.github/scripts/release-build.sh` runs `nix build .#release-<arch>` and then
repeats the loader, glibc, deployment-target and `/nix/store` checks and the
smoke test on the result.

The release commands are covered by property tests, not only examples:
`release verify` is checked against generated ELF and Mach-O headers (every
store path is refused, system-only linkage passes, damaged input never
panics), `--since` against every way of naming a boundary, `release prepare`
against any change to a tracked file, and the Homebrew upload against any
version and checksum. The `release_verify` target in `tools/fuzz` fuzzes the
verifier with arbitrary bytes in the nightly `cuenv-fuzz` workflow.

### How a release happens

1. Run `cuenv release prepare` (`--version X.Y.Z` to choose the version). It
   commits `release: X.Y.Z` on `release/X.Y.Z`: the workspace and internal
   dependency versions, every `Cargo.lock` including `apps/cuetty`, and a draft
   of `docs/releases/X.Y.Z.md`. Edit the notes, push the branch, and
   squash-merge the pull request with the title `release: X.Y.Z`. Workspace
   crates that set their own `version` instead of `version.workspace = true`,
   such as the `rscue-*` crates, keep it: `prepare` does not bump them and
   `check` does not require them to match.
2. Run `cuenv release check` on the merge commit. It requires `cuenv-ci`,
   `cuenv-darwin` and `cuenv-arm` to have passed on `main`, because pull
   requests run neither macOS nor ARM jobs, and checks that the versions agree
   and the tag is free.
3. Push an annotated bare-version tag (`git tag -a X.Y.Z`) and publish the
   GitHub release. The `cuenv-release` workflow then builds the binaries, runs
   `cuenv release verify` on them (a binary that links outside the system, such
   as into `/nix/store`, is refused before anything is uploaded), uploads each
   as `cuenv-<target>` with a `.sha256` file through
   `cuenv release binaries --publish-only --backend github`, publishes the CUE
   module, and runs `cuenv release homebrew` to push the formula to the
   Homebrew tap. The `release-dry-run` workflow rehearses the builds, the
   verify gate and the GitHub upload (`publish.github-dry-run`, no token).
   `scripts/ci/publish-github.sh` is no longer referenced; it stays until one
   real release has gone through the new task, as a fallback to run by hand.

`cuenv release homebrew` and `cuenv release binaries` are the `cuenv release`
commands the pipeline runs. Homebrew's generated formula and the way it is
pushed to the tap are covered by the `cuenv-homebrew` tests, which run on every
pull request; the GitHub upload is covered by the `cuenv-release` and
`cuenv-github` tests and the dry run above.

### Release tooling for other projects

`cuenv release prepare`, `version`, `publish` and `binaries`, and the
`cuenv changeset` commands, are available to projects that want version bumps
from conventional commits or changesets. Versions are determined from commit
messages:

- `feat:` - Minor version bump (e.g., 0.8.0 → 0.9.0)
- `fix:` or `perf:` - Patch version bump (e.g., 0.8.0 → 0.8.1)
- `feat!:` or `BREAKING CHANGE:` - Major version bump (e.g., 0.8.0 → 1.0.0)

```bash
# Create a changeset for specific packages
cuenv changeset add --packages cuenv-core:minor --summary "Add new feature"

# Or generate from conventional commits
cuenv changeset from-commits --since 0.9.0

# Check pending changesets
cuenv changeset status

# Preview version changes
cuenv release version --dry-run

# Apply version changes (updates Cargo manifests and changelogs)
cuenv release version

# Keep the workspace lockfile in sync before committing
cuenv exec -- cargo update --workspace

# See publish order
cuenv release publish --dry-run

# Publish crates in dependency order
cuenv release publish
```

Avoid `cargo publish --workspace` for cuenv releases. Workspace crates can have publish-time
dependency ordering constraints that `cuenv release publish` handles explicitly.

When applying a manual patch release outside the release tooling, keep the root
`[workspace.package]` version and every internal `[workspace.dependencies]`
version in `Cargo.toml` on the same semver value, then refresh `Cargo.lock` so
all workspace crate package entries match. `apps/cuetty` is a separate Cargo
workspace whose `Cargo.lock` pins the path dependency `cuengine`; set that
entry's version to the same value. A stale entry fails the `checks.cuetty` CI
job on the release commit, after the tag already exists. Add release notes at
`docs/releases/<version>.md`. Do not edit `cue.mod/module.cue` for a
release-only version bump unless there is a separate CUE module metadata
change.

Dependabot does not rebase its pull requests automatically
(`rebase-strategy: "disabled"` in `.github/dependabot.yml`). Release commits
change every workspace version in `Cargo.lock`, so open Cargo updates used to
rebase as each release started, and their CI took the x86 runners the release
binaries were waiting for. Comment `@dependabot rebase` on a Dependabot pull
request when it is about to be merged.

For release-only version bumps from an already-green `main`, skip local test
execution and the full root flake check. Verify that `HEAD` is the green
`origin/main` commit, Cargo manifests and `Cargo.lock` agree on the target
version, `Cargo.lock` only updates workspace package versions, locked Cargo
metadata succeeds, and `git diff --check` passes before committing and tagging.
Use the broader gate for any release that also changes code, schema, workflows,
dependencies, features, or behavior.

## IDE Setup

### VS Code

Recommended extensions:

- rust-analyzer
- Even Better TOML
- cuelang.cue

**settings.json:**

```json
{
  "rust-analyzer.cargo.features": "all",
  "rust-analyzer.check.command": "clippy"
}
```

### IntelliJ/CLion

- Install Rust plugin
- Configure Rust toolchain from Nix shell if using Nix

### Neovim

With nvim-lspconfig:

```lua
require('lspconfig').rust_analyzer.setup{
  settings = {
    ["rust-analyzer"] = {
      cargo = { features = "all" },
      check = { command = "clippy" }
    }
  }
}
```

## See Also

- [Contributing Guide](/how-to/contribute/) - Contribution workflow
- [Architecture](/explanation/architecture/) - System design
- [API Reference](/reference/rust-api/) - Public APIs
