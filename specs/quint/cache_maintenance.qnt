// -*- mode: Bluespec; -*-
//
// Local cache maintenance against concurrent task use: `cuenv cache gc`,
// `prune` and `verify --repair` (crates/cas/src/maintenance.rs) while tasks
// look up, materialize, write blobs and commit action-cache entries
// (crates/task-exec/src/executor.rs, crates/cas/src/{cas,action_cache}.rs).
//
// The protocol under test is one advisory lock file, `.maintenance.lock`:
//   - a task takes it SHARED for a whole cache transaction (lookup plus
//     materialize; or every blob write plus the action-cache commit, and the
//     background publish that reads the blobs again), without waiting;
//   - maintenance takes it EXCLUSIVE without waiting, and fails with "local
//     cache is busy" when any shared holder exists;
//   - maintenance deletes the blobs no surviving action entry references,
//     except blobs written inside the grace window.
//
// Two action entries share blob 1 (entry 1 names {1}, entry 2 names {1, 2}),
// so reference counting after an eviction is exercised.
//
// Abstractions:
// - Time is the `tick` act: it ends the grace window of every blob.
//   Ticks may happen at any point, so the grace window is never relied on
//   for safety; it only helps when it is wider than a transaction, and the
//   model checks that nothing needs it.
// - A transaction that cannot get the shared lock (maintenance running)
//   does not touch the cache: the executor logs "cache transaction
//   unavailable" and runs the task uncached.
// - Evictions (max age, size budget) are an arbitrary subset of entries.
//
// Check (about 1 s):
//   quint verify cache_maintenance.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// Mutations (the invariant should fail):
// - LOCK_SCOPE = "per_op": a task takes the shared lock around each single
//   blob write and around the commit, not across the transaction. GC runs
//   between the blob writes and the commit, deletes the unreferenced blobs
//   once the grace window ends, and the commit then names deleted blobs.
// - GC_LOCKED = false: maintenance runs without the exclusive lock.
// - READ_LOCKED = false: a hit is materialized without the shared lock.
//
// Model checking of a finite instance, not a proof for all sizes.
module cache_maintenance {

  pure val ENTRY_IDS = Set(1, 2)
  pure val BLOBS = Set(1, 2)
  pure def refs(a: int): Set[int] = if (a == 1) Set(1) else Set(1, 2)

  // "transaction" is the code. "per_op" restores one lock per cache call.
  pure val LOCK_SCOPE = "transaction"
  pure val GC_LOCKED = true
  pure val READ_LOCKED = true
  pure val GC_RUNS = 2

  type Task = {
    kind: str,            // "writer" | "reader"
    act: int,
    pc: str,
    todo: Set[int],       // blobs still to write
    toRead: Set[int],     // blobs still to read
  }

  type Gc = {
    pc: str,              // "idle" | "locked" | "snapshot" | "sweep" | "done"
    runs: int,
    kept: Set[int],       // blobs the snapshot says survive
    victims: Set[int],    // blobs still to delete
  }

  var blobs: Set[int]                 // blobs on disk
  var fresh: Set[int]                 // blobs inside the grace window
  var entries: Set[int]               // action-cache entries on disk
  var shared: int                     // shared lock holders
  var exclusive: bool
  var tasks: int -> Task
  var gc: Gc
  var missedRead: bool                // a reader found a blob it had checked gone

  pure val TASK_IDS = Set(1, 2, 3)

  action init = all {
    blobs' = Set(), fresh' = Set(), entries' = Set(),
    shared' = 0, exclusive' = false,
    tasks' = Map(
      1 -> { kind: "writer", act: 2, pc: "idle", todo: refs(2), toRead: Set() },
      2 -> { kind: "writer", act: 1, pc: "idle", todo: refs(1), toRead: Set() },
      3 -> { kind: "reader", act: 2, pc: "idle", todo: Set(), toRead: Set() },
    ),
    gc' = { pc: "idle", runs: 0, kept: Set(), victims: Set() },
    missedRead' = false,
  }

  pure def canShare(ex: bool): bool = not(ex)

  // ---- tasks ---------------------------------------------------------------

  action task_step(t: int): bool = {
    val k = tasks.get(t)
    val per = LOCK_SCOPE == "per_op"
    any {
      // Writer: take the shared lock (once, or per operation).
      all { k.kind == "writer", k.pc == "idle", canShare(exclusive),
        shared' = shared + 1, exclusive' = exclusive,
        tasks' = tasks.set(t, { ...k, pc: "writing" }),
        blobs' = blobs, fresh' = fresh, entries' = entries, gc' = gc, missedRead' = missedRead },

      // Writer: put one blob (LocalCas::put_*), still holding the lock.
      all { k.kind == "writer", k.pc == "writing", k.todo != Set(),
        nondet b = k.todo.oneOf()
        all {
          blobs' = blobs.union(Set(b)), fresh' = fresh.union(Set(b)),
          // per_op: the lock is released after each write
          shared' = if (per) shared - 1 else shared,
          tasks' = tasks.set(t, { ...k, todo: k.todo.exclude(Set(b)),
                                  pc: if (per) "between" else "writing" }),
          exclusive' = exclusive, entries' = entries, gc' = gc, missedRead' = missedRead,
        } },

      // per_op: re-take the lock for the next call.
      all { k.kind == "writer", k.pc == "between", canShare(exclusive),
        shared' = shared + 1, exclusive' = exclusive,
        tasks' = tasks.set(t, { ...k, pc: "writing" }),
        blobs' = blobs, fresh' = fresh, entries' = entries, gc' = gc, missedRead' = missedRead },

      // Writer: LocalActionCache::update commits the entry, then releases.
      all { k.kind == "writer", k.pc == "writing", k.todo == Set(),
        entries' = entries.union(Set(k.act)),
        shared' = if (per) shared else shared - 1,
        tasks' = tasks.set(t, { ...k, pc: if (per) "commit_locked" else "done" }),
        blobs' = blobs, fresh' = fresh, exclusive' = exclusive, gc' = gc, missedRead' = missedRead },
      all { k.kind == "writer", k.pc == "commit_locked",
        shared' = shared - 1,
        tasks' = tasks.set(t, { ...k, pc: "done" }),
        blobs' = blobs, fresh' = fresh, entries' = entries, exclusive' = exclusive,
        gc' = gc, missedRead' = missedRead },

      // Reader: shared lock, then lookup. A miss ends the transaction.
      all { k.kind == "reader", k.pc == "idle",
        or { not(READ_LOCKED), canShare(exclusive) },
        shared' = if (READ_LOCKED) shared + 1 else shared, exclusive' = exclusive,
        tasks' = tasks.set(t, { ...k, pc: "lookup" }),
        blobs' = blobs, fresh' = fresh, entries' = entries, gc' = gc, missedRead' = missedRead },
      all { k.kind == "reader", k.pc == "lookup",
        val hit = entries.contains(k.act)
        // missing_blobs: a hit whose blobs are not all present is a miss.
        val complete = refs(k.act).forall(b => blobs.contains(b))
        all {
          tasks' = tasks.set(t, if (hit and complete) { ...k, pc: "reading", toRead: refs(k.act) }
                                else { ...k, pc: "release" }),
          shared' = shared, exclusive' = exclusive, blobs' = blobs, fresh' = fresh,
          entries' = entries, gc' = gc, missedRead' = missedRead,
        } },
      // materialize_outputs: read each blob; one that vanished is a failure.
      all { k.kind == "reader", k.pc == "reading", k.toRead != Set(),
        nondet b = k.toRead.oneOf()
        all {
          tasks' = tasks.set(t, { ...k, toRead: k.toRead.exclude(Set(b)) }),
          missedRead' = (missedRead or not(blobs.contains(b))),
          shared' = shared, exclusive' = exclusive, blobs' = blobs, fresh' = fresh,
          entries' = entries, gc' = gc,
        } },
      all { k.kind == "reader", k.pc == "reading", k.toRead == Set(),
        tasks' = tasks.set(t, { ...k, pc: "release" }),
        shared' = shared, exclusive' = exclusive, blobs' = blobs, fresh' = fresh,
        entries' = entries, gc' = gc, missedRead' = missedRead },
      all { k.kind == "reader", k.pc == "release",
        shared' = if (READ_LOCKED) shared - 1 else shared,
        tasks' = tasks.set(t, { ...k, pc: "done" }),
        exclusive' = exclusive, blobs' = blobs, fresh' = fresh, entries' = entries,
        gc' = gc, missedRead' = missedRead },
    }
  }

  // ---- maintenance ---------------------------------------------------------

  action gc_step: bool = any {
    // try_lock_cache_exclusively: no waiting; a holder makes it fail.
    all { gc.pc == "idle", gc.runs < GC_RUNS,
      or { not(GC_LOCKED), and { shared == 0, not(exclusive) } },
      exclusive' = if (GC_LOCKED) true else exclusive, shared' = shared,
      gc' = { ...gc, pc: "snapshot", runs: gc.runs + 1 },
      blobs' = blobs, fresh' = fresh, entries' = entries, tasks' = tasks, missedRead' = missedRead },

    // Index entries, evict an arbitrary subset, resolve what survives.
    all { gc.pc == "snapshot",
      nondet evicted = entries.powerset().oneOf()
      val surviving = entries.exclude(evicted)
      val kept = surviving.fold(Set(), (acc, a) => acc.union(refs(a)))
      all {
        entries' = surviving,
        gc' = { ...gc, pc: "sweep", kept: kept,
                victims: blobs.filter(b => not(kept.contains(b)) and not(fresh.contains(b))) },
        blobs' = blobs, fresh' = fresh, shared' = shared, exclusive' = exclusive,
        tasks' = tasks, missedRead' = missedRead,
      } },

    // Sweep: delete one victim at a time, from the snapshot.
    all { gc.pc == "sweep", gc.victims != Set(),
      nondet b = gc.victims.oneOf()
      all {
        blobs' = blobs.exclude(Set(b)),
        gc' = { ...gc, victims: gc.victims.exclude(Set(b)) },
        fresh' = fresh, entries' = entries, shared' = shared, exclusive' = exclusive,
        tasks' = tasks, missedRead' = missedRead,
      } },
    all { gc.pc == "sweep", gc.victims == Set(),
      gc' = { ...gc, pc: "idle" },
      exclusive' = if (GC_LOCKED) false else exclusive,
      blobs' = blobs, fresh' = fresh, entries' = entries, shared' = shared,
      tasks' = tasks, missedRead' = missedRead },
  }

  // The grace window ends for every blob.
  action tick = all {
    fresh' = Set(),
    blobs' = blobs, entries' = entries, shared' = shared, exclusive' = exclusive,
    tasks' = tasks, gc' = gc, missedRead' = missedRead,
  }

  action quiescent = all {
    TASK_IDS.forall(t => tasks.get(t).pc == "done"),
    gc.runs == GC_RUNS, gc.pc == "idle",
    blobs' = blobs, fresh' = fresh, entries' = entries, shared' = shared,
    exclusive' = exclusive, tasks' = tasks, gc' = gc, missedRead' = missedRead,
  }

  action step = any {
    nondet t = TASK_IDS.oneOf()
    task_step(t),
    gc_step,
    tick,
    quiescent,
  }

  // ---- properties ----------------------------------------------------------

  // A committed action entry names only blobs on disk: a later hit never
  // finds the cache holding less than the entry promises.
  val noDanglingEntry = entries.forall(a => refs(a).forall(b => blobs.contains(b)))

  // A hit that passed missing_blobs never fails mid-materialization.
  val noMissedRead = not(missedRead)

  // The lock is exclusive: never a shared holder beside maintenance.
  val lockExcludes = not(exclusive and shared > 0)

  val safety = and { noDanglingEntry, noMissedRead, lockExcludes }

  // ---- witnesses (each expected to be VIOLATED) ----------------------------

  // Non-vacuity: a reader can get a hit, and GC can delete a blob.
  val neverHit = TASK_IDS.forall(t => tasks.get(t).pc != "reading")
  val neverSweeps = not(gc.pc == "sweep" and gc.victims != Set())
}
