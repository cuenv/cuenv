# Quint specs

Models of cuenv protocols that fail only under concurrency, lost responses
and partial failures. TLC (through `quint verify --backend=tlc`) explores
every reachable state of each model's finite instance.

| Spec | Code it models | Checked in CI |
| --- | --- | --- |
| `object_state_cas.qnt` | object-store state backend: lock, conditional PUTs, retries (`crates/infrastructure/src/state/object/store/object_state_store.rs`), and the CLI's release retry (`crates/cuenv/src/commands/infrastructure/lock.rs`) | `safety`, `unlockReportsTruth` |
| `hook_runs.qnt` | hook runs in one directory across processes: reservation, worker, hook child, cancellation, publish and operator recovery, with processes dying between any two file writes (`crates/hooks/src/state/coordinator.rs`, `crates/cuenv/src/hook_supervisor.rs`) | `safety` |
| `infrastructure_changes.qnt` | provider changes the state may not learn: in-flight markers, unrecorded-change files and `state recover` (`crates/infrastructure/src/engine/infrastructure_engine.rs`, `crates/infrastructure/src/unrecorded.rs`, `crates/infrastructure/src/in_flight.rs`) | `safety` |
| `apply_batches.qnt` | an apply that runs independent operations at once and writes their state together: batch rules, marker before call, record and marker removal in one write, group commit with a lost answer (`crates/infrastructure/src/engine/infrastructure_engine.rs`, `crates/infrastructure/src/state/object/store/object_state_store.rs`) | `safety` |
| `state_migration.qnt` | `state migrate` forward, rollback and copy-back: source fence, target commit receipt, rollback lock and tombstone, manifest (`crates/cuenv/src/commands/infrastructure/migrate.rs`, `crates/infrastructure/src/state/object/store/legacy_migration.rs`) | `safety` |
| `sql_state_store.qnt` | SQL state backends (Turso, D1): lock row, writes fenced by the lock and serial, retried statements (`crates/infrastructure/src/state/sql/implementation.rs`), and the CLI's release retry | `safety`, `unlockReportsTruth` |
| `cache_maintenance.qnt` | local cache `gc`, `prune`, `verify --repair` and the automatic size and age pass against concurrent tasks: the shared and exclusive `.maintenance.lock`, grace window, evictions by size and by last use, a pass cut off by a crash or its time limit between any two deletions, two passes at once (`crates/cas/src/maintenance.rs`, `crates/cas/src/budget.rs`, `crates/task-exec/src/executor.rs`) | `safety` |
| `service_session.qnt` | who owns `.cuenv/run/<hash>/`: two `cuenv up` controllers racing, crashes, PID reuse, and `cuenv down` (`crates/services/src/session.rs`) | `safety` |
| `task_cleanup.qnt` | task `cleanup`: tasks that name one cleanup, a failing or skipped user, fail-fast on or off, a dependent that waits for the cleanup, one interrupt and a second one that skips it (`crates/task-graph/src/graph/cleanup.rs`, `crates/task-exec/src/graph_walk.rs`) | `safety` |
| `task_locks.qnt` | task `lock`: two or three runs naming one lock, the lock taken only after a cache miss, the cache looked up again once it is held, release after the result is recorded, a holder dying anywhere (`crates/task-exec/src/task_lock.rs`, `crates/task-exec/src/executor.rs`) | `safety` |
| `vcs_sync.qnt` | `cuenv sync vcs` interrupted between prepare, install and the `cuenv.lock` save: the next sync must not be refused (`crates/cuenv/src/commands/sync/providers/vcs/vcs_sync_provider.rs`, `crates/cuenv/src/commands/sync/providers/vcs/materialization.rs`) | `safety` |
| `task_cache.qnt` | layered task cache: local and remote CAS and action cache (`crates/cas`, `crates/cas-remote`, `crates/task-exec/src/cache.rs`) | `safety`, `fixes` |

Run what CI runs (the `cuenv-quint-specs` flake check, about a minute):

```bash
nix build .#checks.x86_64-linux.cuenv-quint-specs -L --accept-flake-config
```

Or one spec, with quint on `PATH`:

```bash
quint verify task_cache.qnt --backend=tlc --tlc-config=tlc.json --invariants safety fixes
```

`tlc.json` caps TLC's JVM heap; quint's default is 8 GiB.

The models are written by hand from the code, so CI checks the model, not the
Rust. Change a model in the same pull request as the protocol it describes.
Each model has mutation switches (constants at the top). Setting one to
another value turns off one mechanism or restores an earlier, buggy version
of it; the invariants should then fail, which shows they still guard what
they are meant to. In `object_state_cas.qnt`,
`RELEASE = "trusting"` restores the CLI that reported a lock gone on a retried
release as "no longer held", and `READBACK_WRITER = false` confirms a
timed-out release without its writer nonce; both fail `unlockReportsTruth`.
In `hook_runs.qnt`, spawning a hook before the reservation says a child is
starting, starting a run while another reserves the directory, finishing a
run before its child is reaped, and publishing after a cancellation was
accepted each fail `safety`.
In `infrastructure_changes.qnt`, writing the marker after the provider call,
not writing it, plans that ignore it, recovery that clears the marker first,
and recovery that clears another run's marker each fail `safety`.
In `apply_batches.qnt`, starting an operation before what it depends on is
recorded, calling the provider without a marker, and writing the record and
the marker removal separately each fail `safety`.
In `state_migration.qnt`, a rollback that ignores writes made since the
commit, one that does not tombstone the target, and a forward that reads the
source before fencing it each fail `safety`.
In `sql_state_store.qnt`, writes without the lock guard or without the
expected serial fail `safety`, and treating a retried lock DELETE that
removes nothing as "already gone" fails `unlockReportsTruth`.
In `cache_maintenance.qnt`, a shared lock per cache call instead of per
transaction, maintenance without its exclusive lock, and a hit materialized
without the shared lock each fail `safety`.
In `service_session.qnt`, `LOCKING = "pid"` restores the PID probe: two
controllers run at once, a running controller is not the one `session.json`
names, `cuenv down` signals an unrelated process that inherited a dead
controller's PID, and `cuenv up` refuses to start because of that process;
each fails `safety`.
In `vcs_sync.qnt`, `ACCEPT_WANTED = false` restores the check that refuses a
checkout whose marker names the commit about to be installed; one install and
a crash before the lockfile save then fails `recoverable`.
In `task_cache.qnt`, each switch turns off one integrity mechanism of the
cache and fails `safety` or `fixes`.

This is model checking of small instances (two clients or machines, one record
or action, a few retries and faults), not a proof for every size.
