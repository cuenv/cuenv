---
id: ADR-0008
title: "Hermetic, Input-Addressed Task Execution with Persistent Cache"
description: "Hermetic task workspaces, content-addressed cache keys, and cache layout."
status: Accepted
decision_date: 2025-10-07
approvers:
  - Core Maintainers
related_features: []
supersedes: []
superseded_by: []
---


## Implementation status

This ADR records the accepted design, not the shipped behaviour. As of the
hermetic/CAS roadmap
(`docs/design/specs/2026-09-20-hermetic-execution-and-cas-roadmap.md`):

- **Decision 2 (hermetic execution) is implemented and on by default.** The
  directory-only isolation this ADR describes is the default tier
  (`hermetic.sandbox: "dir"`): every hermetic host task runs in a per-action
  directory populated solely from declared inputs, even when result caching
  is disabled, and only declared outputs are copied back.
  `hermetic: sandbox: "none"` is the explicit opt-out.
  Input resolution is independent of result-cache eligibility: an empty input
  set produces an empty execution root, and `cache: mode: "never"` or
  `CUENV_CACHE=off` does not expose the checkout. A task whose inputs cannot be
  resolved fails rather than downgrading. Network isolation and OS-level
  sandbox tiers remain phase 1 of the roadmap.
- **Decision 3 (cache key) shipped with one change.** The key no longer
  contains the cuenv package version — that invalidated every entry on every
  release — nor ambient host environment variables. It records the declared
  CUE environment plus the names a task lists in `hermetic.passthrough`, and
  an execution-semantics version that is bumped only when execution
  semantics change.
- **Decision 4 (storage layout) is superseded.** Results are stored in a
  content-addressed store plus an action cache
  (`~/.cache/cuenv/{cas,ac}/sha256/…`) speaking the Bazel Remote Execution
  API v2 — messages are REAPI protobuf and digests are taken over those
  bytes — not the `tasks/<key>/` layout described below. There is no
  `workspace.tar.zst` snapshot. Outputs *are* materialized on a hit, staged
  first so a missing blob cannot leave a half-restored tree.
- **Decision 6 (CLI UX) is not implemented.** There are no
  `--materialize-outputs` or `--show-cache-path` flags, and no `cuenv cache`
  command surface. Cache hits, misses, and structured skip reasons are
  reported through the event system.

## Context

Tasks must execute deterministically from a set of explicitly declared inputs and produce a set of declared outputs. To enable reproducibility and performance, we want a persistent, content-addressed cache that skips reruns when inputs and execution context are identical. Hermeticity here refers to a directory-only isolation model: the task runs in a clean working directory populated solely from declared inputs.

## Decisions

1. Inputs/Outputs syntax

- Accept files, directories, and glob patterns (e.g., `src/**/*.ts`) relative to the env.cue root.
- Globs are first-class for both inputs and outputs.

2. Hermetic execution

- Each task runs in a fresh working directory pre-populated only with its resolved inputs.
- Directory-only isolation; no network isolation.
- Input paths and the working directory are relative to the VCS workspace
  root, so the execution root mirrors the repository layout (action semantics
  v4). A task whose directory lies outside its project sees its inputs where
  the checkout has them.
- Symlinked inputs are followed, as Bazel follows symlinked source files: the
  target's contents are hashed and staged as a regular file at the link's
  path. Globs descend through directory symlinks only when they stay inside
  the workspace; a path named explicitly is followed wherever it leads.
  Dangling selected symlinks are errors. The content-addressed store keeps
  symbolic links in output trees: targets must be relative, and a link may
  climb above its tree only as far as the policy of the output allows. A tree
  is written by one routine that creates links and never writes through one.
  An output directory is stored twice: as the REAPI `Tree` blob the action
  result names, and as a hierarchy of `Directory` blobs whose root digest the
  result also records. A task that declares exactly such a directory as an
  input, in a run where an earlier task built or restored it, is keyed on that
  root digest and the directory is never walked or hashed; on a cache miss it
  is staged from the store's blobs. A link the directory holds may leave it
  only as far as the working directory, and only to something the task
  declared: a link to anything else fails the task before it runs, naming the
  link. A directory nothing in the run built is walked as before. A task that
  reads another task's `outputFiles` is keyed the same way, for an output that
  is a path or a glob such as `packages/*/node_modules`, as long as the
  pattern selected directories only; an output glob does not descend into a
  directory it selected, and selecting a link itself is an error. A cache hit
  leaves an output directory alone when a stamp, written when the directory
  was last captured or restored, still names the tree the hit would restore
  and the directory still has the fingerprint (names, kinds, sizes,
  modification times and modes, never contents) it had then; a directory
  edited or added to since is restored,
  and a hit checks only the blobs that name each stored directory, not every
  file below it; a file the store has lost is found when the directory is
  restored or staged, and is stored again from the workspace if the workspace
  still holds the tree the key names.
  A link that stays inside the workspace is kept as a link (a REAPI
  `SymlinkNode` in the input root, with its text relative to its own
  directory) when what it points at is itself an input of the action, and the
  files copied through it are dropped: an isolated Bun or pnpm install is
  layout, not just files, since a package finds its dependencies beside its
  real location. A link whose destination is not an input fails a task that
  runs in an execution root, naming the link, instead of being followed and
  copied: the copy is a layout nobody declared. A task that runs in the
  checkout keeps its real links. This changes the meaning of a declaration
  that relied on the copy, which the error says how to fix.
  Inputs are copied, digest-verified,
  and assigned the executable mode recorded in the action key; a hard link to
  a file of the live workspace is forbidden because a task could mutate the
  workspace through it. The one exception is a directory staged from the
  store: a file of it that needs no mode of its own is a second name for the
  store's blob, which is read-only, and the file is checked after the run (size,
  modification time and inode, never its bytes). A task that wrote to one, as
  its owner or as root, fails with the file named, and the blob is evicted so
  that nothing is staged from it. Executables are copies. A blob is sealed when it
  is stored (read-only, and a modification time whose nanoseconds no write
  leaves behind), and one that is not sealed is hashed before it is shared,
  cloned or copied, so a task staged while another has written through a
  shared file gets the right bytes or an error; a task that shared the blob
  fails as well and is not recorded. On Linux (`FICLONE`) and macOS (`clonefile`, APFS) a file is first cloned from the
  blob (a reflink) where the file system can, which is a file of its own and
  needs neither the sweep nor a copy; where it cannot, the file is linked or
  copied and verified as before, and the store remembers which device pairs refused, so a restore onto ext4 or tmpfs asks once and not for each file. The hand-written `reflink` workflow (GitHub-hosted runner; Namespace runners cannot attach loop devices) loop-mounts an xfs image with reflink
  enabled and runs the store's clone test on it, because no runner's default file system clones.

3. Cache key

- SHA256 over a canonical JSON envelope containing:
  - Sorted list of `{path, content_hash}` for all resolved input files
  - `command`, `args`, and `shell` (if any)
  - Resolved environment variables for the task (after env policies)
  - `cuenv` version and platform triple
- Full hex digest used as the key.

4. Cache behavior and storage

- On key hit: skip execution entirely and log a cache-hit message. Outputs are not materialized by default.
- Cache is persisted under `~/.cuenv/cache/tasks/<key>/` containing:
  - `metadata.json` (canonical envelope and execution metadata)
  - `outputs/` tree with declared outputs only
  - `logs/` for stdout and stderr (captured when available)
  - `workspace.tar.zst` snapshot of the full hermetic workspace
- No GC; manual cleanup only.

5. Outputs and undeclared writes

- Only declared outputs are indexed and persisted to `outputs/`.
- Writes to undeclared paths are allowed but produce a WARN log and are not cached as outputs.
- No implicit coupling: a task must explicitly list the outputs of its dependencies as inputs.

6. CLI UX

- On hit: `Task <name> cache hit: <key>. Skipping execution.`
- On miss: `Task <name> executing hermetically… key <key>`
- Flags added (no behavior change by default):
  - `--materialize-outputs <dir>`: copy cached outputs into `dir` on cache hit
  - `--show-cache-path`: print the cache path `~/.cuenv/cache/tasks/<key>`

## Consequences

- Deterministic, reproducible execution based on explicit inputs.
- Large performance wins from skipping reruns on unchanged inputs.
- Clear separation between indexed outputs and incidental writes in the workspace.
- Simpler mental model for dependencies: no implicit output injection.

## Future Work

- Optional network sandboxing or policy controls.
- Cache GC policies and pruning tools.
- Partial materialization strategies and remote cache backends.
