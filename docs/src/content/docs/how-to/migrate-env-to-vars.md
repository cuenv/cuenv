---
title: Migrate env to vars
description: Rewrite a 0.x project's env into vars and per-consumer pulls with cuenv migrate env
---

cuenv 1.0 replaces the project-level `env` with `vars`. A variable in `vars` is
delivered to nothing by itself: a task, service, `cuenv exec` command, shell or
infrastructure run names the variables it needs, `NPM_TOKEN: vars.NPM_TOKEN`.
A variable that differs by environment or context is a `schema.#Scoped` value
with a `default` and the specific values. See the 1.0 environment reference for
the new form. This page covers moving an existing module to it.

`cuenv migrate env` does the move for you, keeps what each consumer receives,
and tells you about everything it cannot keep or will not guess.

## Run it

```bash
# Show what would change; nothing is written.
cuenv migrate env

# Write it.
cuenv migrate env --write

# Format what was written, then look at the diff.
cuenv fmt --fix
git diff
```

The command works on the whole CUE module that contains `--path` (default `.`),
because a package file in a parent directory applies to every project below it.
Run it from a clean checkout so the diff is only the migration.

It evaluates the CUE package `cuenv`; if your project files use another package name, pass `--package NAME`. When it finds no project in the package it changes nothing and says so.

It needs an evaluated module, so run `cuenv sync` first if the module imports
generated provider types.

## What it does

| In 0.x | Written |
| --- | --- |
| `env: NAME: value` | `vars: NAME: value` |
| `env: {NAME: {value: V, policies: [...]}}` | `vars: NAME: V`, and only the consumers the policy allowed pull it |
| `env: environment: production: NAME: V` | `vars: NAME: schema.#Scoped & {default: ..., production: V}` and `environments: {production: {}}` |
| `env: context: workload: NAME: V` | a `workload` key in the scoped value (the context stays in `contexts`) |
| a `#TaskFilter` context | removed; the tasks it matched pull the variables it set |
| `infrastructure.state.s3.context: apply: {accessKeyId, ...}` | `accessKeyId: schema.#Scoped & {default: ..., apply: ...}` |
| `env.NAME` read from another field | `vars.NAME` (`vars.NAME.default` when the variable is now scoped) |

A variable that has an environment or context arm anywhere in a set of files
that move together is a `schema.#Scoped` value everywhere, so one name never has
two shapes. Its original value becomes `default`.

It then adds the pulls. Each task, service, shell and infrastructure block gets
exactly the variables the old `env` delivered to it, worked out from the
policies (`allowTasks` matches the task, `name.child` and `name[0]`) and from the
`#TaskFilter` contexts. Pull sets shared by several consumers are written once
as a `let _pullsN` and reused. A file that now uses `schema.` and did not import
it gets the import, and a `let` that only the removed policies used is removed,
because CUE rejects an unused `let`.

Everything outside the replaced spans is left exactly as it was, comments
included.

## What it checks

When it can load a schema that has `vars` (the module's `github.com/cuenv/cuenv`
dependency at 1.0 or later, or a checkout you give with `--schema DIR`), it
evaluates the rewritten module in a scratch copy and compares, for every task,
service, shell and infrastructure run, the variables it receives and their
values, with no environment selected and under each environment. A difference
stops the rewrite and is reported. Without such a schema the last line says the
rewrite was not verified; check a few consumers with
`cuenv env print --task NAME`.

## What it tells you

- `warning:` lines name what a project loses silently. There is one per
  project for **`cuenv exec -- COMMAND`**, which used to receive every
  variable. Commands are named in `exec` now, so add
  `exec: <command>: env: {NAME: vars.NAME}` for each command that needs
  variables. The warning lists every variable `exec` no longer receives. Look
  for scripts and workflows that call `cuenv exec`, because they are not in the
  CUE the command reads.
- `note:` lines are changes that cannot be exact:
  - **Pruning.** Everything is kept exact, so a project that inherits a large root
    `env` gets a long pull list. Delete the pulls it does not need; that is the
    point of the new form.
- **Infrastructure actions.** `allowInfrastructure` limited a variable to some
  actions. The command never widens that to every action. A variable limited to
  `plan` and `apply` becomes a scoped value keyed by a context that matches
  those actions, with no `default`:
  `TOKEN: schema.#Scoped & {infra_apply_plan: ...}` and
  `contexts: infra_apply_plan: schema.#When & {infrastructure: "apply|plan"}`.
  Actions outside the list do not receive it, as before. A limit that cannot be
  written this way (a variable with several definitions, or one that is also
  allowed to tasks or `exec`) is reported as `NOT MIGRATED`.
- **Definitions the 1.0 schema no longer has.** `schema.#Environment & {...}`
  becomes an open struct, because it was only a map of variables. A reference to
  `schema.#Policy`, `#EnvironmentVariableWithPolicies`, `#Env` or
  `#InfrastructureAction` is reported as `NOT MIGRATED` at its file and line, in
  any package of the module.
- **A `#When` context cell with an environment** (`context: workload:
  environment: production: NAME: ...`). The old form set the variable only
  while context `workload` was active and environment `production` was
  selected. `#When` has no `environment` fact, so a `workload` key would set it
  in every environment, and a token meant for production would reach every
  run. The command keeps one shape, because it is exact: a context whose only
  fact is `infrastructure: null` (every consumer except the infrastructure
  engine), on a variable whose other arms are contexts that name an
  infrastructure action (`plan: NAME: ...`). The cells move to a second
  variable, `NAME_WORKLOAD` (the context's name, upper-cased; a numeric suffix
  is added if the name is taken), declared as a scoped value with only the
  environment keys. Every consumer except the infrastructure engine pulls it as
  `NAME: vars.NAME_WORKLOAD`; the infrastructure engine keeps `vars.NAME`. Any
  other context-by-environment combination is `NOT MIGRATED` at its file and
  line. The file is left alone, and you scope the variable by hand.
- **A task written inline in a pipeline** (an entry of `ci.pipelines.<p>.tasks`
  that is a task struct, such as `tasks: [_t.deploy]` evaluated inside a
  definition) is a copy of the task, so the pulls written on the project's own
  `tasks.deploy` do not reach it. The command writes everything else, then
  reports each such task as `INCOMPLETE: file:line: ... still needs NAME, ...`
  at the file and line of the `pipelines` declaration (including one in a
  definition the project imports) and exits non-zero, so a deploy is never left
  without its token unnoticed. Finish it by hand: pull the variables in the
  inline task's own `env` with `NAME: vars.NAME` (a shared definition can take
  the pulls as a parameter), or name the project's task in the pipeline. Run the
  command again: it compares each inline task with the project task it copies
  (same `command` and `args`) and exits zero once the inline task pulls
  everything that task does.
- `NOT MIGRATED: file:line: reason` lines are what it will not guess: an `env`
  that is a reference rather than a struct written out, `env` inside a `let`,
  embedding or comprehension, a label that is not a plain name, a use of the whole
  `env` struct. Fix those by hand and run the command again. It is safe to rerun:
  a migrated module has nothing left to rewrite.

Nothing is written while any file is `NOT MIGRATED`, so a module is never left
half migrated.

## The module dependency

The command also moves `cue.mod/module.cue` from `github.com/cuenv/cuenv@v0`
to `@v1` at version `v1.0.0`; imports stay as they are. If both majors are
listed (what `cue mod get ...@latest` leaves behind), it deletes the `@v0`
entry, because CUE cannot choose between them. Such a module does not evaluate
as it is, so the command reads it from a scratch copy that keeps the `@v0`
entry, where the old `env` is still valid, and shows the removal in the dry-run
diff. The file is written only with `--write`. `v1.0.0` must be published
before the migrated module can be loaded.

## Not covered

- Tasks that contributors inject (`cuenv:contributor:*`) are not in the
  evaluated project the command reads, so they get no pulls. If a contributor's
  tasks relied on the project `env`, add the pulls in the contributor.
- `cuenv exec` commands named in scripts, workflows or Makefiles.
- `cue export` and `cue eval` work on the result, but a project that
  imports generated provider packages needs `cuenv sync` first, as before.

## Checking the result

```bash
cuenv fmt --fix
cuenv sync --check
cue export .:cuenv   # plain cue must still work
cuenv env print --task build
```
