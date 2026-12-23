# cuenv

One typed config for your whole project. Define your environment variables,
secrets, tasks, and CI in [CUE](https://cuelang.org); cuenv validates them,
resolves secrets at runtime, runs your tasks, and generates your pipelines.

[![License: AGPL v3](https://img.shields.io/badge/License-AGPL%20v3-blue.svg)](https://www.gnu.org/licenses/agpl-3.0)
[![Build Status](https://github.com/cuenv/cuenv/actions/workflows/cuenv-ci.yml/badge.svg)](https://github.com/cuenv/cuenv/actions/workflows/cuenv-ci.yml)
[![Crates.io](https://img.shields.io/crates/v/cuenv)](https://crates.io/crates/cuenv)

> [!IMPORTANT]
> **1.0.0 lands in January 2027, with one large change.** Top-level `env`
> becomes `vars`, and tasks, `exec`, the shell and infrastructure name the
> variables they want instead of receiving everything. Per-environment values
> move to a single scoped type. Existing 0.x configs will need migrating; the
> [migration guide](https://cuenv.dev/how-to/migrate-to-1-0/) has the steps. The
> design is on its way and is not on `main` yet.

> [!WARNING]
> **Rapid iteration in progress.** I'm actively exploring the right APIs and
> schema to handle everything cuenv needs to do. Expect breaking changes between
> releases during this period. If you're using cuenv, be prepared for things to
> break.

## What is cuenv?

Most projects accumulate a pile of loosely related config. A `.env` file (or an
`.envrc`) for variables. A `Makefile` or `justfile` for tasks. A hand-written
`.github/workflows/*.yml` that tries to stay in sync with both. Nothing
validates any of it, secrets end up committed in `.env` files, and the three
slowly drift apart.

cuenv replaces that pile with a single `env.cue`. You describe your project once
in CUE — a typed configuration language — and cuenv handles the rest:

- **Validates** every value against a schema before anything runs.
- **Resolves secrets at runtime** from your provider, without writing them to disk.
- **Runs your tasks** with dependency ordering, parallelism, and optional caching.
- **Generates CI** workflows from the same task definitions.

It's written in Rust and evaluates CUE in process with rscue, a Rust CUE
evaluator that lives in this repository. The project moves
fast (see the warning above), but the environment, task, and GitHub CI paths are
in daily use.

## Feature matrix

Everything cuenv offers today, with an honest status. **Stable** is safe to rely
on, **Partial** works within documented limits, and **Preview** exists in the
schema but isn't usable yet. The
[schema status page](https://cuenv.dev/reference/schema/status/) is the
authoritative source.

| Capability | Status | Notes |
| --- | --- | --- |
| Typed environment variables | Stable | Enums, bounds, regex, defaults, interpolation, per-environment overrides |
| `cuenv exec` — run a command in the resolved environment | Stable | |
| Secrets: env vars, custom CLI, 1Password, Infisical | Stable | Resolved at runtime, redacted from output |
| Secrets: AWS, GCP | Stable | Runtime resolvers are registered; values are redacted from output |
| Secrets: Vault | Preview | Schema-only; no runtime resolver is registered |
| Tasks: parallel groups, ordered sequences, `dependsOn` | Stable | Dependencies are CUE references, checked at evaluation |
| Task parameters & output references | Stable | Pass CLI args; wire one task's stdout into another |
| Content-addressed task caching | Stable | Opt-in via `cache.mode` with `inputs`/`outputs` |
| `timeout`, `retry`, `continueOnError`, group `maxConcurrency` | Stable | Enforced by the task executor; there is no global concurrency limit |
| Shell integration & directory hooks | Stable | Auto-load on `cd`, with an approval gate (`cuenv allow`) |
| CI: GitHub Actions generation (`cuenv sync ci`) | Stable | |
| CI: run pipelines locally (`cuenv ci`) | Stable | |
| CI: contributors (auto-injected setup tasks) | Stable | |
| CI: Buildkite export | Partial | |
| CI: GitLab | Preview | `cuenv sync ci` rejects it until an emitter exists |
| Formatting (`cuenv fmt`) | Stable | rust, nix, go, cue |
| Code generation (`cuenv sync codegen`) | Partial | Generates files; not all file types fully enforced |
| Rules → `.gitignore`, `.dockerignore`, `.editorconfig`, `CODEOWNERS` | Stable | From `.rules.cue` via `cuenv sync` |
| Multi-source tools (`cuenv tools`) | Stable | Nix, GitHub releases, Rustup, URL, OCI |
| Lockfile resolution (`cuenv sync lock`) | Stable | Pins OCI image digests into `cuenv.lock` |
| VCS dependencies (`cuenv sync vcs`) | Stable | Single-subdirectory materialization |
| Runtimes: Nix, devenv | Stable | Provision tools for tasks and `exec` |
| Runtime: OCI binaries | Partial | |
| Runtime: container | Preview | |
| Container image build (`cuenv build`) | Partial | Docker/buildx and Nix delivery work; other backend behavior remains incomplete |
| Long-running services (`cuenv up`/`ps`/`down`/`logs`/`restart`) | Partial | Task and image dependencies resolve through the task DAG; readiness, ports, and watch modes supported |
| Changesets (`cuenv changeset`) | Stable | |
| Release automation (`cuenv release`) | Partial | version/publish/binaries; config-driven parts incomplete |

## A complete example

Here is a small project — a typed environment with a runtime secret, plus a few
tasks. Save it as `env.cue`:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project & {
	name: "checkout-api"
}

env: {
	// Only these three values are accepted; defaults to "development".
	NODE_ENV: "development" | "staging" | "production" | *"development"

	// Ordinary values, with CUE interpolation.
	HOST: "127.0.0.1"
	PORT: "8080"
	URL:  "http://\(HOST):\(PORT)"

	// Resolved at runtime from 1Password. Never written to disk or your shell.
	DATABASE_PASSWORD: schema.#OnePasswordRef & {
		ref: "op://Engineering/checkout-db/password"
	}
}

tasks: {
	// The three children run in parallel.
	check: schema.#TaskGroup & {
		type: "group"
		lint:  schema.#Task & {command: "npm", args: ["run", "lint"]}
		types: schema.#Task & {command: "npm", args: ["run", "typecheck"]}
		test:  schema.#Task & {command: "npm", args: ["test"]}
	}

	// Waits for `check`; only re-runs when its inputs change.
	build: schema.#Task & {
		command:   "npm"
		args:      ["run", "build"]
		dependsOn: [check]
		inputs:    ["src/**", "package.json"]
		outputs:   ["dist/**"]
		cache: mode: "read-write"
	}
}
```

List what the project defines:

```console
$ cuenv task
Tasks from env.cue:
├─ build [1]
└─ check
   ├─ check.lint
   ├─ check.test
   └─ check.types

(5 tasks, 0 groups, 0 cached)
```

Print the resolved environment. Secrets are resolved from your provider at print
time and shown redacted, never in the clear:

```bash
cuenv env print
```

Run a task. `check` runs its three children in parallel; `build` waits for them
to pass and is skipped on a cache hit when nothing changed:

```bash
cuenv task build
```

Run any command inside the same validated environment:

```bash
cuenv exec -- npm start
cuenv exec -e production -- ./deploy.sh
```

## Why CUE?

A `.env` file is just strings, so nothing catches `NODE_ENV=prodction` until
something breaks at runtime. [CUE](https://cuelang.org) is a typed configuration
language: you describe the *shape* of valid config, and evaluation fails loudly
when a value doesn't fit.

```cue
env: {
	NODE_ENV: "development" | "staging" | "production" | *"development" // an enum, default development
	PORT:     >0 & <65536 | *3000                                       // a bounded number, default 3000
	TIMEOUT:  string | *"30s"                                           // any string, default 30s
}
```

Each field declares what counts as valid and what it defaults to. Set
`NODE_ENV: "prod"` and cuenv refuses to run, pointing at `env.NODE_ENV`. CUE also
composes: you can `import` shared definitions and reuse them across services in
a monorepo, instead of copy-pasting `.env` files. Patterns (`=~"^https://"`) and
many other constraints work the same way.

New to CUE? The [CUE site](https://cuelang.org) is the best starting point; you
only need the basics to be productive with cuenv.

## Install

```bash
# Nix
nix profile install github:cuenv/cuenv

# Cargo
cargo install cuenv
```

See [Install cuenv](https://cuenv.dev/how-to/install/) for other platforms,
shell integration, and verification steps.

## CLI at a glance

```bash
cuenv exec -- <command>   # run a command in the validated environment (alias: x)
cuenv task [name]         # list tasks, or run one (alias: t)
cuenv env print           # show the resolved environment (secrets redacted)
cuenv env list            # list available environments
cuenv shell init <shell>  # print shell integration for bash/zsh/fish
cuenv allow / deny        # approve or revoke hook execution for a directory
cuenv sync ci             # generate CI workflows from your pipelines
cuenv fmt                 # format CUE and other configured languages
```

Common flags: `-e/--env <name>` selects an environment, `-p/--path <dir>` points
at the directory holding your CUE files, and `-L/--level <level>` sets log
verbosity. Full details live in the [CLI reference](https://cuenv.dev/reference/cli/).

## Status

| Area                          | Where it stands                                                  |
| ----------------------------- | ---------------------------------------------------------------- |
| CUE evaluation engine         | Solid — in-process evaluation on rscue, no Go toolchain          |
| Environments & `exec`         | Solid                                                            |
| Tasks (`task`)                | Solid for groups, sequences, deps, params, output refs, caching  |
| Secrets                       | env / exec / 1Password / Infisical / AWS / GCP work; Vault is schema-only |
| Shell integration & hooks     | Solid                                                            |
| CI generation                 | GitHub works; Buildkite partial; GitLab schema-only              |
| Tools, codegen, rules, release| In progress — see the schema status page                         |
| Services, container runtime   | Partial — see the schema status page                             |

## How it compares

cuenv overlaps with several tools at once. Roughly:

| Capability             | cuenv               | Make    | Taskfile | direnv  | dotenv |
| ---------------------- | ------------------- | ------- | -------- | ------- | ------ |
| Typed/validated config | yes (CUE)           | no      | no       | no      | no     |
| Environment management | yes, typed          | no      | no       | yes     | yes    |
| Runtime secrets        | yes                 | no      | no       | no      | no     |
| Task dependencies      | yes                 | yes     | yes      | no      | no     |
| Parallel execution     | yes, by default     | `-j`    | limited  | no      | no     |
| Content-addressed cache| yes, opt-in         | no      | no       | no      | no     |
| CI generation          | yes (GitHub today)  | no      | no       | no      | no     |
| Shell integration      | yes                 | no      | no       | yes     | no     |

The point isn't to win every row — it's that cuenv keeps environments, tasks,
and CI in one validated source instead of three that drift.

## Contributing

Contributions are welcome. cuenv is licensed under AGPL-3.0.

```bash
git clone https://github.com/cuenv/cuenv
cd cuenv

# Enter the dev environment (or `direnv allow` if you use direnv)
nix develop

# Project automation lives in cuenv itself
cuenv task fmt.check
cuenv task lint
cuenv task test.unit
cuenv task build
```

See [Develop cuenv](https://cuenv.dev/how-to/develop-cuenv/) and
[Contribute](https://cuenv.dev/how-to/contribute/) for the full workflow.

### Architecture

```
cuenv/
├── crates/
│   ├── rscue/      # Rust CUE evaluator (parser, loader, evaluator, export)
│   ├── cuengine/   # CUE module evaluation on rscue
│   ├── core/       # Environment resolution, errors, contributors
│   ├── task-exec/  # Task scheduling, processes, caching
│   ├── cuenv/      # CLI and TUI
│   ├── events/     # Event system for UI frontends
│   ├── workspaces/ # Monorepo and package-manager detection
│   ├── ci/         # CI pipeline integration
│   ├── release/    # Version management and publishing
│   ├── codegen/    # CUE-based code generation
│   ├── ignore/     # Ignore-file generation
│   ├── codeowners/ # CODEOWNERS generation
│   ├── github/     # GitHub provider
│   ├── gitlab/     # GitLab provider
│   └── bitbucket/  # Bitbucket provider
├── schema/         # CUE schema definitions
├── examples/       # Runnable CUE configurations
└── docs/           # Documentation site (cuenv.dev)
```

## License

Licensed under the [GNU Affero General Public License v3.0](license.md).

**Why AGPL?** It keeps cuenv open source while leaving room for a sustainable
business: modifications and hosted services built on cuenv stay open source too.

## Links

- **Documentation**: [cuenv.dev](https://cuenv.dev)
- **CUE language**: [cuelang.org](https://cuelang.org)
- **Discussion**: [GitHub Discussions](https://github.com/cuenv/cuenv/discussions)
