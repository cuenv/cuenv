---
title: Migrate to 1.0
description: Move a 0.x project to cuenv 1.0. The four steps, what breaks, and the error you see for each break
---

cuenv 1.0.0 lands in January 2027. It has one large change and a short list of
smaller breaks. The large change: the project-level `env` becomes `vars`, and a
task, script, service, `exec` command, the shell or the infrastructure engine
receives only the variables it names. Per-environment and per-context values
move into one type, `schema.#Scoped`.

The upgrade is mostly mechanical. `cuenv migrate env` rewrites your CUE, moves
the schema dependency in `cue.mod/module.cue` to `@v1`, and checks that every
consumer still receives what it received before. You do the rest by hand: a few
settings that changed behaviour (see [What else breaks](#what-else-breaks)).

## Upgrade in four steps

### 1. Update the binary

Install cuenv 1.0 as described in [Install cuenv](/how-to/install/) and check
it:

```bash
cuenv version
```

A 1.0 binary still evaluates a module whose schema dependency is 0.x. That is
what makes the next step possible.

### 2. Rewrite `env` into `vars`

Run the command from a clean checkout, so the diff is only the migration. It
works on the whole CUE module, because a package file in a parent directory
applies to every project below it:

```bash
cuenv migrate env --schema ~/src/cuenv   # show the diff, write nothing
cuenv migrate env --schema ~/src/cuenv --write
cuenv fmt --fix
git diff
```

Run it before you change the schema dependency, because the old forms have to
evaluate for the command to read them. `--schema` points at a checkout of the
cuenv repository at the 1.0.0 tag, which has the 1.0 schema. While the module still depends on a 0.x
schema, cuenv uses it to evaluate the rewritten files in a scratch copy and to
compare what every task, service, shell and infrastructure run receives, with
no environment selected and under each declared environment. It ends with a
line such as `verified: 3 consumers of 1 projects receive the same variables
with the same values as before`. Without `--schema` and without a 1.0 schema
dependency it cannot check its work, and says so.

What it does, and what it will not guess, is covered in
[Variables: `env` becomes `vars`](#variables-env-becomes-vars). It writes
nothing while any file is reported `NOT MIGRATED`.

The command also moves `cue.mod/module.cue` from `github.com/cuenv/cuenv@v0`
to `@v1` at `v1.0.0`; `v1.0.0` has to be published before the migrated module
can be loaded. The rewritten files only evaluate against the 1.0 schema, so
commit both changes together.

### 3. Check the schema dependency

The CUE module is `github.com/cuenv/cuenv@v1` from 1.0. `cuenv migrate env
--write` makes the change below, and removes the `@v0` entry when the module
lists both majors. Make it by hand if you do not use the command. In
`cue.mod/module.cue`, replace the `@v0` entry:

```cue
// before
deps: "github.com/cuenv/cuenv@v0": v: "v0.94.0"

// after
deps: "github.com/cuenv/cuenv@v1": v: "v1.0.0"
```

Imports stay as they are: `import "github.com/cuenv/cuenv/schema"`.
[Configure a project](/how-to/configure-a-project/#moving-from-the-0x-schema-to-10) has the short version of this step.

**Do not run `cue mod get github.com/cuenv/cuenv@latest`.** It adds the `@v1`
entry next to the `@v0` one and leaves both:

```cue
deps: {
	"github.com/cuenv/cuenv@v0": v: "v0.94.0"
	"github.com/cuenv/cuenv@v1": v: "v1.0.0"
}
```

With two majors and no default, plain `cue export` then fails:

```
example.com/shop@v0: import failed: cannot find package "github.com/cuenv/cuenv/schema": cannot find module providing package github.com/cuenv/cuenv/schema:
```

`cue mod tidy` does not repair it. `cuenv migrate env --write` removes the
`@v0` line; by hand, delete it, or mark the `@v1` entry `default: true`.
Starting from a module with no cuenv dependency,
`cue mod get github.com/cuenv/cuenv@v1` writes the right entry.

A project that imports generated infrastructure provider types also needs
`cuenv sync` after this step (see
[Provider types need `cuenv sync`](#provider-types-need-cuenv-sync)).

### 4. Check it

Plain CUE has to work on every cuenv project. Check that first, then look at
what each consumer receives:

```bash
cue export .:cuenv > /dev/null
cue eval -c .:cuenv > /dev/null

cuenv env print                          # each variable and who pulls it
cuenv env print --task build -e production
cuenv sync --check
cuenv sync ci --check
```

Package `cuenv` is the default. For another package, pass its name instead of
`cuenv`.

## Variables: `env` becomes `vars`

This is the change that touches every project. A 0.x project declared `env`, and
every task, `cuenv exec` command and shell received all of it unless a policy
said otherwise. In 1.0 `vars` is only a dictionary. A variable reaches a
process when that process's `env` names it, `NPM_TOKEN: vars.NPM_TOKEN`.
[Environment variables](/how-to/typed-environments/) describes the model.

Here is a 0.x project with a plain value, a value per environment, and a secret
that only `publish` may read:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "shop"

env: {
	NPM_REGISTRY: "https://registry.npmjs.org"
	API_URL:      "http://localhost:3000"
	NPM_TOKEN: {
		value: schema.#OnePasswordRef & {ref: "op://eng/npm/token"}
		policies: [{allowTasks: ["publish"]}]
	}

	environment: production: API_URL: "https://api.shop.dev"
}

tasks: {
	build: schema.#Task & {
		command: "bun"
		args: ["run", "build"]
	}
	publish: schema.#Task & {
		command: "npm"
		args: ["publish"]
		dependsOn: [build]
	}
}
```

`cuenv migrate env --write` and `cuenv fmt --fix` turn it into this. It passes
plain `cue export` and `cue eval -c` against the 1.0 schema:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "shop"

vars: {
	NPM_REGISTRY: "https://registry.npmjs.org"
	API_URL: schema.#Scoped & {
		default:    "http://localhost:3000"
		production: "https://api.shop.dev"
	}
	NPM_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/npm/token"}
}
environments: {production: {}}

tasks: {
	build: schema.#Task & {
		command: "bun"
		args:    ["run", "build"]
	}
	publish: schema.#Task & {
		command:   "npm"
		args:      ["publish"]
		dependsOn: [build]
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
let _pulls1 = {
	API_URL:      vars.API_URL
	NPM_REGISTRY: vars.NPM_REGISTRY
}
tasks: {
	build: env: _pulls1
	publish: env: {
		API_URL:      vars.API_URL
		NPM_REGISTRY: vars.NPM_REGISTRY
		NPM_TOKEN:    vars.NPM_TOKEN
	}
}
shell: {
	env: _pulls1
}
```

The policy is gone, and nothing is lost: only `publish` names `NPM_TOKEN`.
`cuenv env print` shows it:

```
API_URL [scoped]: task build, task publish, shell
NPM_REGISTRY [plain]: task build, task publish, shell
NPM_TOKEN [secret]: task publish
```

The command keeps every consumer exactly as it was, so a project that inherited
a large root `env` gets a long list of pulls. Delete the ones a consumer does
not need. That is the point of the new form.

| In 0.x | In 1.0 |
| --- | --- |
| `env: NAME: V` | `vars: NAME: V`, pulled by each consumer: `NAME: vars.NAME` |
| `env: NAME: {value: V, policies: [{allowTasks: [...]}]}` | `vars: NAME: V`; the tasks that were allowed pull it |
| `allowExec: [...]` | `exec: <command>: env: {...}`, keyed by the command as typed |
| `allowInfrastructure: [...]` | a scoped value keyed by a context that matches those actions, pulled in `infrastructure: env` |
| `env: environment: production: NAME: V` | a `production` key in `schema.#Scoped`, and `environments: production: {}` |
| `env: context: plan: NAME: V` | a `plan` key in `schema.#Scoped` |
| `contexts: NAME: schema.#TaskFilter & {...}` | removed; the task that needs the variable pulls it |
| `infrastructure.state.s3.context.apply: {...}` | `schema.#Scoped` on `accessKeyId`, `secretAccessKey` and `sessionToken` |
| `scriptDirs: [{path: "tools"}]` | `scriptDirs: "tools": {}` |
| `-e NAME` with any name | `-e NAME` with a declared environment |

What the command does not do, and what it tells you instead:

- **`cuenv exec -- COMMAND`** used to receive every variable. Commands are
  named in `exec` now, and the command prints one `warning:` per project that
  lists the variables `exec` no longer receives. Add
  `exec: psql: env: {DATABASE_URL: vars.DATABASE_URL}` for the commands that
  need variables, and look for scripts and workflows that call `cuenv exec`,
  because they are not in the CUE the command reads.
- **`allowInfrastructure`** limited a variable to some infrastructure actions.
  The command keeps that: a variable limited to `plan` and `apply` becomes a
  scoped value with no `default`, keyed by a context that matches those actions
  (`TOKEN: schema.#Scoped & {infra_apply_plan: ...}` and
  `contexts: infra_apply_plan: schema.#When & {infrastructure: "apply|plan"}`).
  A limit that cannot be written that way is reported as `NOT MIGRATED`.
- **Contributor tasks** (`cuenv:contributor:*`) are not in the evaluated
  project, so they get no pulls. If one relied on the project `env`, add the
  pull in the contributor.
- **`NOT MIGRATED: file:line: reason`** lines are what it will not guess: an
  `env` that is a reference rather than a struct written out, `env` inside a
  `let`, an embedding or a comprehension, a label that is not a plain name, a
  use of the whole `env` struct. Fix those by hand and run it again. A migrated
  module has nothing left to rewrite, so rerunning is safe.

### Shapes the command splits or refuses

Two shapes cannot be rewritten one to one. The command either handles one
exact case, or stops and leaves every file alone.

**A variable set for a context and an environment together.** In 0.x
`env: context: deploy: environment: production: NAME` set the variable only
while context `deploy` was active and environment `production` was selected.
`#When` has no `environment` fact, so a `deploy` key in a scoped value would set
it in every environment, and a production token would reach every run. Before:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "shop"

contexts: {
	plan:   schema.#When & {infrastructure: "plan"}
	deploy: schema.#When & {infrastructure: null}
}

env: {
	context: {
		plan: DEPLOY_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/deploy/read-only"}
		deploy: environment: production: DEPLOY_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/deploy/production"}
	}
}

tasks: ship: schema.#Task & {
	command: "wrangler"
	args: ["deploy"]
}
```

The command splits the variable in one case only: the context's sole fact is
`infrastructure: null` (every consumer except the infrastructure engine) and
the variable's other arms are contexts that name an infrastructure action, as
`plan` does here. The environment cells move to a second variable,
`DEPLOY_TOKEN_DEPLOY` (the context name, upper-cased), keyed by environment
only. Every consumer except the infrastructure engine pulls it as
`DEPLOY_TOKEN: vars.DEPLOY_TOKEN_DEPLOY`:

```cue
package cuenv
import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "shop"

contexts: {
	plan:   schema.#When & {infrastructure: "plan"}
	deploy: schema.#When & {infrastructure: null}
}

vars: {
	DEPLOY_TOKEN: schema.#Scoped & {
		plan: schema.#OnePasswordRef & {ref: "op://eng/deploy/read-only"}
	}
	DEPLOY_TOKEN_DEPLOY: schema.#Scoped & {
		production: schema.#OnePasswordRef & {ref: "op://eng/deploy/production"}
	}
}
environments: {production: {}}

tasks: ship: schema.#Task & {
	command: "wrangler"
	args:    ["deploy"]
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
tasks: {
	ship: env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN_DEPLOY
	}
}
shell: {
	env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN_DEPLOY
	}
}
```

Every other combination is reported as `NOT MIGRATED` at its file and line,
for example when the variable also has a `default`. Nothing is written until you
scope that variable by hand. Follow the example above: give the cells their own
variable with only environment keys, and have each consumer that needs the
value pull it.

**A task written inline in a pipeline.** An entry of `ci.pipelines.<p>.tasks`
that is a task struct is a copy, so the pulls the command writes on the
project's own `tasks` do not reach it. Take a project whose old `env` delivered
`DEPLOY_TOKEN` to an inline `deploy` task:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "shop"

env: DEPLOY_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/deploy/token"}

tasks: build: schema.#Task & {
	command: "bun"
	args: ["run", "build"]
}

ci: {
	providers: ["github"]
	pipelines: release: {
		when: branch: "main"
		tasks: [
			_t.build,
			schema.#Task & {
				description: "deploy"
				command:     "wrangler"
				args: ["deploy"]
				dependsOn: [_t.build]
			},
		]
	}
}
```

The command writes everything else, including the `vars` and the pulls on the
project's own tasks. It reports each such task as `INCOMPLETE`, one line per
inline task, and exits with code 3, the same code as `NOT MIGRATED`, so a deploy
is never left without its token unnoticed:

```
INCOMPLETE: env.cue:20: in ``: `ci.pipelines.release.tasks[1]` still needs DEPLOY_TOKEN. An inline task in a pipeline is a copy that the pulls on the project's own tasks do not reach: pull the variables in its own `env` with `NAME: vars.NAME`, or name the project's task in the pipeline
rewrote 1 file(s); some inline pipeline tasks are still INCOMPLETE, see above
verified: 3 consumers of 1 projects receive the same variables with the same values as before, except the inline pipeline tasks reported INCOMPLETE
```

Finish it by hand. The usual fix is to pull the variable in the inline task's
own `env`:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

let _t = tasks

name: "shop"

vars: {
	DEPLOY_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/deploy/token"}
}

tasks: build: schema.#Task & {
	command: "bun"
	args:    ["run", "build"]
}

ci: {
	providers: ["github"]
	pipelines: release: {
		when: branch: "main"
		tasks: [
			_t.build,
			schema.#Task & {
				description: "deploy"
				command:     "wrangler"
				args:        ["deploy"]
				env: DEPLOY_TOKEN: vars.DEPLOY_TOKEN
				dependsOn: [_t.build]
			},
		]
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
tasks: {
	build: env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
}
shell: {
	env: {
		DEPLOY_TOKEN: vars.DEPLOY_TOKEN
	}
}
```

The new line is the `env` in the `deploy` task. Run the command
again. The old `env` is gone, so it compares each inline task with the project
task it copies (same `command` and `args`), and it reports `INCOMPLETE` again,
naming the twin task that pulls the variable, while the inline task lacks one.
When the inline task pulls what its twin does, it exits 0 with `rewrote 0
file(s)`.

The other fix is to name the project's task in the pipeline: move the inline task
into `tasks` and put `_t.deploy` in `pipelines`. Do that in the 0.x file before
you run the command and the pull is written on `tasks.deploy`; after the run, add
the pull by hand. A task that comes from a definition the project imports cannot
see `vars`, so pass the pulls in as a parameter of the definition,
`taskEnv: {NAME: vars.NAME}`, filled from the project's own pulls.

### What the old forms look like now

A project that still declares a removed form fails evaluation, and cuenv ends
its error with the rewrite and `cuenv migrate env`. For the forms below, plain
`cue export` shows only CUE's own error:

- The top-level `env`: `` `env` was removed in 1.0: declare `vars` and pull each
  variable by name in the consumer that needs it, for example
  `tasks.build.env: NPM_TOKEN: vars.NPM_TOKEN`. `cuenv migrate env` rewrites a
  project. ``
- `infrastructure.state.s3.context`: `` `infrastructure.state.s3.context` was
  removed in 1.0: make `accessKeyId`, `secretAccessKey` and `sessionToken`
  schema.#Scoped values with a key per context ``.
- The policy form, `vars: TOKEN: {value: "x", policies: [...]}`. CUE says
  `conflicting values {value:"x",...} and [...#EnvPart]`; cuenv adds `This
  project uses a form removed in 1.0` and the rewrite.
- The list form of `scriptDirs`. CUE says `scriptDirs: conflicting values [...]
  and {[#AnchoredPath]:#ScriptDirectory} (mismatched types list and struct)`;
  cuenv adds that `scriptDirs` is a map keyed by directory.
- `schema.#TaskFilter`. CUE says `undefined field: #TaskFilter`; cuenv adds that
  a context matches the facts of an invocation and a task names the variable it
  needs.
- A misspelt key of a scoped value, `prodution`: `` `prodution` is not a declared
  environment or context ``. Plain `cue export` reports it too.

Only the list form of `scriptDirs` needs a hand rewrite: the `path` becomes the
key.

### Contexts and state credentials

The two things that most often carry a context are credentials for plan and
apply, and the credentials of the state bucket. Both become a `schema.#Scoped`
value with a key per context. Before:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "shop"

contexts: {
	plan:  schema.#When & {infrastructure: "plan"}
	apply: schema.#When & {infrastructure: "apply|import|destroy"}
}

env: context: {
	plan: CLOUDFLARE_API_TOKEN:  schema.#OnePasswordRef & {ref: "op://eng/cloudflare/read-only"}
	apply: CLOUDFLARE_API_TOKEN: schema.#OnePasswordRef & {ref: "op://eng/cloudflare/read-write"}
}

infrastructure: state: s3: {
	bucket:          "shop-state"
	region:          "auto"
	endpoint:        "https://0123456789abcdef.r2.cloudflarestorage.com"
	accessKeyId:     schema.#OnePasswordRef & {ref: "op://eng/state/read-only-id"}
	secretAccessKey: schema.#OnePasswordRef & {ref: "op://eng/state/read-only-key"}
	context: apply: {
		accessKeyId:     schema.#OnePasswordRef & {ref: "op://eng/state/read-write-id"}
		secretAccessKey: schema.#OnePasswordRef & {ref: "op://eng/state/read-write-key"}
	}
}
```

After:

```cue
package cuenv

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "shop"

contexts: {
	plan:  schema.#When & {infrastructure: "plan"}
	apply: schema.#When & {infrastructure: "apply|import|destroy"}
}

vars: {
	CLOUDFLARE_API_TOKEN: schema.#Scoped & {
		plan:  schema.#OnePasswordRef & {ref: "op://eng/cloudflare/read-only"}
		apply: schema.#OnePasswordRef & {ref: "op://eng/cloudflare/read-write"}
	}
}

infrastructure: state: s3: {
	bucket:   "shop-state"
	region:   "auto"
	endpoint: "https://0123456789abcdef.r2.cloudflarestorage.com"
	accessKeyId: schema.#Scoped & {
		default: schema.#OnePasswordRef & {ref: "op://eng/state/read-only-id"}
		apply:   schema.#OnePasswordRef & {ref: "op://eng/state/read-write-id"}
	}
	secretAccessKey: schema.#Scoped & {
		default: schema.#OnePasswordRef & {ref: "op://eng/state/read-only-key"}
		apply:   schema.#OnePasswordRef & {ref: "op://eng/state/read-write-key"}
	}
}

// Written by `cuenv migrate env`: what the old `env` delivered, now pulled by name.
infrastructure: {
	env: {
		CLOUDFLARE_API_TOKEN: vars.CLOUDFLARE_API_TOKEN
	}
}
```

The value of a scoped variable is the one under the active context's key, else
the one under the selected environment's key, else `default`. A variable with
none of them is not delivered, so a variable that exists only for `apply` needs
no `default`. Two active contexts that both have a key are an error.
`#TaskFilter` is gone, and so is any context that selected on a task name; a
task that needs a variable now pulls it in its own `env`. See
[Contexts](/how-to/contexts/).

### `-e` needs a declared environment

In 0.x an unknown name selected nothing and the base values applied, without an
error. In 1.0 the name has to be declared in `environments`:

```
$ cuenv env print -e nope
× CLI/configuration error: environment 'nope' is not declared in project
  'shop'; declared environments: production
```

A project that used `-e` with a name that appeared nowhere in `env` fails now.
Declare the environment, or drop the flag.

## What else breaks

These changes do not depend on `env`. Each lists what you see and what to do.

### Hermetic CI tasks

`cuenv ci` runs every task through the executor `cuenv task` uses, cached or
not. A task's `timeout` and `retry` now apply in CI, a task that times out or
fails the run is stopped with its whole process group, and the child
environment follows `hermetic`:

- `hermetic: false` tasks inherit the runner's environment, minus the
  credentials cuenv withholds from tasks, plus the variables they pull.
- Hermetic tasks, the default, see only what the project and the task declare,
  plus the host variables in `hermetic: {passthrough: [...]}`. `HOME` is a fixed
  task home, not the runner's.

The filesystem follows too. A hermetic task runs in an execution root that
holds only its declared `inputs`, whether or not it is cached. A default
hermetic task that reads an undeclared file passed in CI before and fails now,
and a file it writes without declaring it in `outputs` is not copied back.
Declare what the task reads and writes, or set `hermetic: false` (or
`hermetic: {sandbox: "none"}`) to run in the checkout. See
[How tasks run under `cuenv ci`](/how-to/ci/#how-tasks-run-under-cuenv-ci).

### Links in hermetic Bun and pnpm workspaces

A hermetic task keeps a symlink that stays inside the workspace as a link, so
an installed `node_modules` keeps its layout. A link in a walked input whose
destination is not also an input fails the task before it runs, with a message
naming the link and where it points. Before, cuenv copied the destination
silently. Declare what the link points at: the install task's `outputFiles`, a
package's `#Files`, or `schema.#ModuleFiles`. Links that leave the workspace are
still followed. The recipe is an install task whose `outputs` list the
`node_modules` directories, and consumers that list
`tasks.install.outputFiles` among their `inputs`; see
[Run tasks](/how-to/run-tasks/). The built-in Bun contributor's install stays
non-hermetic (`hermetic: false`), so a hermetic consumer declares its own
install task or runs with `hermetic: false`.

### Linux binaries are static musl

The Linux release binaries are static musl executables, for x86-64 and
aarch64. They run on any Linux, with no interpreter and no tie to `/nix/store`.
musl reads `/etc/hosts` and `/etc/resolv.conf` and has no NSS plugins, so names
that need an mDNS (`.local`), LDAP or NIS lookup no longer resolve. Plain DNS,
private DNS servers and `/etc/hosts` entries are unaffected. If a task or a
cache endpoint relies on a `.local` name, use the address or a DNS name.
Only the Linux binaries change.

### Provider types need `cuenv sync`

This applies to a project that imports generated infrastructure provider types
(the `registry.terraform.io/...` packages under `cue.mod/gen`). An ordinary
command, such as `cuenv env print`, `task`, `exec`, `ci` or `fmt`, no longer
downloads or starts a provider to make those types. Before it evaluates the
module, it compares the imports with `cuenv.lock` and the files already in
`cue.mod/gen`. When a type is missing, or does not match the pin, the command
stops:

```
Infrastructure provider types need `cuenv sync`:
  registry.terraform.io/cloudflare/cloudflare: generated types are missing or out of date
Run `cuenv sync` to pin or regenerate them from cuenv.lock; cuenv no longer
downloads or runs a provider on an ordinary command.
```

`cuenv sync`, `cuenv infrastructure init` and the `cuenv infrastructure`
commands still fetch the pinned, hash-verified provider and write the types.
Run `cuenv sync` after a clone, after a cuenv upgrade, and after a change to
`cuenv.lock`. In CI, run `cuenv sync` before anything that evaluates the
project, including `cuenv sync ci`. A project that imports no provider types is
unaffected.

### Expanded pipelines get their `changes` and `gate` jobs

An expanded pipeline (one job per task) never applied the pipeline's `changes`
lanes or its `gate`; only the matrix path and one other emit path did.
Documented lanes and gates were silently missing from such workflows. Both are
now applied in every expanded workflow. If your expanded pipeline sets
`changes` or `gate`, the next `cuenv sync ci` adds those jobs and the lane
conditions to the generated workflow. Review the diff before you commit it.

## Adopting the new features

None of these needs a change to a 1.0 project, and each is described in the
[1.0.0 release notes](https://github.com/cuenv/cuenv/blob/main/docs/releases/1.0.0.md):
task locks, changed files as arguments, a cache size and age limit, CI jobs
that batch several tasks, cleanup tasks, output styles, `cuenv task NAME --graph`, `cuenv query` for JSON lists of projects and tasks, and publishing the CUE
module in process.

After the migration, [`cuenv audit`](/how-to/audit/) lists every variable, who
pulls it, and what each task, service and hook launches, without running any of
it. The step-by-step version of the variables change is in
[Migrate env to vars](/how-to/migrate-env-to-vars/).
