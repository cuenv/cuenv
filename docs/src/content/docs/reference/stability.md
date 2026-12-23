---
title: Stability
description: What cuenv promises to keep working from 1.0, what may still change, and how a stable definition is deprecated
---

From 1.0, every definition of the CUE schema and every CLI command is either **stable** or **experimental**. The Stability column of the [schema coverage matrix](https://github.com/cuenv/cuenv/blob/main/docs/design/specs/schema-coverage-matrix.md) says which for each schema definition; this page says which for each command and which fields of a stable definition are covered.

## What `stable` means

A project that evaluates and runs on 1.x keeps doing so on every later 1.y. A stable definition only gains optional fields. Nothing in it is removed, renamed or tightened before 2.0. A field that is to be dropped is deprecated for at least one minor release first, with an entry in the release notes.

`experimental` definitions may change in any release, with an entry in the release notes. Infrastructure is among them. The `internal` stability marks helper types that are not meant to be written by hand.

Infrastructure is experimental at 1.0, so its CUE syntax can change in any 1.x release. What is stored is promised separately: **every 1.x release reads the state files an earlier 1.x release wrote**, whichever backend holds them. A change may add fields and migrate a database forward, but a state an earlier 1.x release wrote never becomes unreadable. A later 1.x release can make infrastructure stable.

`stable` is a promise about the definition and the fields listed below. A stable definition can have a field whose type is experimental, such as the object form of `hermetic` or `ci` on a task. That field stays experimental, and the list says so.

## Stable schema

| Definition | Stable fields |
| --- | --- |
| `#Project`, `#Base` | `name`, `displayName`, `tasks`, `vars`, `environments`, `ci` |
| `#Task` | `command`, `args` (strings), `script`, `scriptShell`, `env`, `dependsOn` (tasks, groups and sequences), `labels`, `inputs` (strings), `outputs`, `cache`, `description`, `params`, `timeout`, `retry`, `continueOnError`, `hermetic` (`true` or `false`) |
| `#TaskGroup` | `type`, `maxConcurrency`, `dependsOn`, `description`, and its member tasks |
| `#TaskSequence` | a list of tasks, groups and sequences |
| `#TaskParams`, `#Param` | all fields |
| `#TaskCachePolicy`, `#TaskCacheMode` | all fields |
| `#EnvironmentVariable` | a string, number or boolean, `#Secret`, `#InterpolatedEnv`, `#EnvPassthrough` and `#Scoped` |
| `#Scoped`, `#ScopedValue`, `#Var` | all fields |
| `#CI`, `#Pipeline` | `providers` (`"github"`), `pipelines`, and on a pipeline `mode` and `tasks` |

Everything else is experimental: the object form of `hermetic`, `shellOptions`, `dir`, `runtime`, `captures` and `ci` on a task; scripts and `scriptDirs`; services; images; infrastructure; release; codegen; tools and runtimes; hooks; formatters; the other secret providers; `when`, `gate`, `changes`, matrix tasks, jobs, contributors and the provider-specific blocks of a pipeline.

## Stable commands

`cuenv version`, `cuenv env`, `cuenv task` (including `--output json`), `cuenv exec`, `cuenv fmt`, `cuenv ci` and `cuenv sync`, with the flags and exit codes the [CLI reference](/reference/cli/) documents for them. Every other command is experimental: `info`, `build`, `up`, `down`, `logs`, `ps`, `query` (its JSON carries its own `version`, and a field is never renamed or removed within one), `restart`, `infrastructure`, `shell`, `allow`, `deny`, `runtime`, `tools`, `secrets`, `changeset`, `release` and `completions`.

## How it is checked

CI evaluates the stable fixtures of the last release against the schema of the commit under test.

- `tests/schema-compat/testdata/stable/NAME/` holds the stable fixtures: small projects that use only stable definitions and fields. Add one, or extend one, when a stable definition gains a field.
- `tests/schema-compat/testdata/released/VERSION/NAME/` is a copy of those fixtures as release `VERSION` shipped them. `ci.schema-compat` (`scripts/check-schema-compat.sh`) evaluates every fixture in it with plain `cue export` and `cue eval -c`, and fails when one no longer does.
- `cuenv release prepare` takes a new copy for the release it prepares. `cuenv release check` refuses a tag whose copy is for another version.

The state promise has its own fixtures. `crates/infrastructure/tests/state-compat/1.0/` holds the files the 1.0 writers produce: the object-storage state document (S3 and R2), once as written and once with a held lock, a last writer, an origin and a field a later release added, and the recovery file of an unrecorded change. `cargo test -p cuenv-infrastructure --test state_compatibility` loads each with the current readers and checks every record. A release that stops one loading fails it; add the files a new format writes next to these and keep the old ones. The Turso and D1 backends keep the promise through their numbered schema migrations, which the migration tests in `state::turso` and `state::d1` run against databases of earlier versions.

Before 1.0 ships, the copy is the 1.0 candidate. It can be rewritten with the change that needs it, in the same pull request.

## Deprecating a stable definition

1. Keep the definition working. Mark it deprecated in the schema comment and the docs, and add the entry to the release notes of the release that ships the mark. Notes live in `docs/releases/`; `cuenv release prepare` adds every section of `docs/releases/unreleased.md` to the new notes and ends them with "Deprecations", so write the entry there while the work happens (the same file takes any other note a release needs, such as what adopters will see change; if the notes of that release already exist, `prepare` merges the file into them without touching what is written there):

   ```markdown
   ## Deprecations

   - `tasks`: `retry` is renamed `retries`; `retry` keeps working until 2.0.
   ```

2. Remove it no earlier than the next major release, and at least one minor release after the one that deprecated it. The pull request that removes it changes the stable fixture and lists the break in `docs/releases/unreleased.md`:

   ```markdown
   ## Deprecations

   - `tasks` (deprecated in 1.4.0): `retry` is gone; use `retries`.
   ```

   `ci.schema-compat` allows a released fixture to stop evaluating only for an entry of this form, when `docs/releases/1.4.0.md` names the same fixture under its own "Deprecations" and 1.4 is an earlier minor release than the last release.

3. Open an issue on each adopter repository that uses the field, before the release that removes it.

An experimental definition needs none of this. Its change is listed in the release notes under "Breaking changes".
