# Unreleased

Notes written while the work happens. `cuenv release prepare` moves every section into the notes of the release it prepares and removes this file.

## What to expect on the next `cuenv sync ci`

- A pipeline in expanded mode with one job per task now gets its `changes` lanes (the `changes` detection job and the lane guards) and its `gate` (the `ci-ok` job), as the matrix workflow already did. They were silently left out before. Neither Rawkode Academy nor Waddle sets `changes` or `gate` on a pipeline, so their generated workflows do not change.

## New

- `outputStyle` on a task, and `--output-style` on `cuenv task` and `cuenv ci`, choose how a task's output is printed: `stream` (the default), `buffer` (the output together when the task ends), `onFailure` (only when it failed) or `none`. Events, `--json`, the cache and exit codes do not change.
- `cuenv task <name> --graph` draws the task graph as a tree, Graphviz DOT (`--format dot`) or Mermaid (`--format mermaid`) and runs nothing. `--dependents` draws what depends on a task and `--mark-affected` marks what `--affected` would select.

## Deprecations
