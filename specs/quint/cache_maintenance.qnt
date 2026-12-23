// -*- mode: Bluespec; -*-
//
// Local cache maintenance against concurrent task use: `cuenv cache gc`,
// `prune` and `verify --repair` (crates/cas/src/maintenance.rs), and the
// automatic pass the same gc makes after `cuenv task` and `cuenv ci`
// (crates/cas/src/budget.rs), while tasks look up, materialize, write blobs
// and commit action-cache entries (crates/task-exec/src/executor.rs,
// crates/cas/src/{cas,action_cache}.rs).
//
// The protocol under test is one advisory lock file, `.maintenance.lock`:
//   - a task takes it SHARED for a whole cache transaction (lookup plus
//     materialize; or every blob write plus the action-cache commit, and the
//     background publish that reads the blobs again), without waiting;
//   - maintenance takes it EXCLUSIVE without waiting, and fails with "local
//     cache is busy" when any shared holder exists;
//   - maintenance deletes action entries first, one at a time, and then the
//     blobs no entry still on disk references, except blobs written inside
//     the grace window. That order is what makes a pass safe to cut off
//     anywhere: by a crash, by `kill`, or by the automatic pass's time limit
//     (it stops deleting at 5 s and leaves the rest for the next pass);
//   - an age limit counts from the entry's last use: a local hit sets the
//     entry's modification time (best effort, when it is over an hour stale),
//     inside the shared-lock transaction of the lookup.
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
// - A size-budget eviction is an arbitrary subset of entries. An age
//   eviction is an arbitrary subset of the entries whose modification time is
//   older than the limit (`stale`): maintenance skips the others, and may
//   skip stale ones (the grace window, the time limit).
// - `age_tick` is time passing: every entry on disk is now older than the age
//   limit by its modification time. `recent` is the truth the code cannot see
//   directly: the entries that were used (hit or written) since the last
//   tick. A pass must never age-evict one of those.
// - Stopping early (the time limit) and dying (a crash) both end a pass
//   between two of its deletions and release the lock; the model has the
//   crash anywhere, and the time limit's one extra move (stop deleting
//   entries but still sweep blobs).
// - Two passes may start at once: the second finds the lock held and does
//   nothing, so passes never overlap.
//
// Check (about 1 s):
//   quint verify cache_maintenance.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// Mutations (the invariant should fail):
// - LOCK_SCOPE = "per_op": a task takes the shared lock around each single
//   blob write and around the commit, not across the transaction. GC runs
//   between the blob writes and the commit, deletes the unreferenced blobs
//   once the grace window ends, and the commit then names deleted blobs.
// - GC_LOCKED = false: maintenance runs without the exclusive lock (two
//   passes overlap: `onePassAtATime`; one overlaps a task: `lockExcludes`).
// - READ_LOCKED = false: a hit is materialized without the shared lock.
// - TOUCH_ON_HIT = false: a hit does not refresh the entry's modification
//   time (the bug fixed in #894). An entry used after the last tick is still
//   stale, so an age pass evicts it: `ageSparesRecentUse` fails.
// - ENTRIES_FIRST = false: blobs are swept before the entries that name them
//   are deleted. A pass cut off between the two leaves entries naming
//   missing blobs: `noDanglingEntry` fails.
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
  pure val TOUCH_ON_HIT = true
  pure val ENTRIES_FIRST = true
  pure val GC_RUNS = 1          // passes per maintenance process
  pure val GC_IDS = Set(1, 2)

  type Task = {
    kind: str,            // "writer" | "reader"
    act: int,
    pc: str,
    todo: Set[int],       // blobs still to write
    toRead: Set[int],     // blobs still to read
  }

  type Gc = {
    pc: str,              // "idle" | "snapshot" | "evict" | "sweep"
    runs: int,
    planned: Set[int],    // entries still to delete
    ageVictims: Set[int], // entries this pass chose to evict by age
    victims: Set[int],    // blobs still to delete
  }

  var blobs: Set[int]                 // blobs on disk
  var fresh: Set[int]                 // blobs inside the grace window
  var entries: Set[int]               // action-cache entries on disk
  var shared: int                     // shared lock holders
  var exclusive: bool
  var tasks: int -> Task
  var gcs: int -> Gc
  var missedRead: bool                // a reader found a blob it had checked gone
  var stale: Set[int]                 // entries whose mtime is older than the age limit
  var recent: Set[int]                // entries used since the last age_tick (ground truth)

  pure val TASK_IDS = Set(1, 2, 3)

  // One no-change action per variable: a step names the ones it leaves alone.
  action keep_blobs = blobs' = blobs
  action keep_fresh = fresh' = fresh
  action keep_entries = entries' = entries
  action keep_shared = shared' = shared
  action keep_exclusive = exclusive' = exclusive
  action keep_tasks = tasks' = tasks
  action keep_gcs = gcs' = gcs
  action keep_missedRead = missedRead' = missedRead
  action keep_stale = stale' = stale
  action keep_recent = recent' = recent

  action init = all {
    blobs' = Set(), fresh' = Set(), entries' = Set(),
    shared' = 0, exclusive' = false,
    tasks' = Map(
      1 -> { kind: "writer", act: 2, pc: "idle", todo: refs(2), toRead: Set() },
      2 -> { kind: "writer", act: 1, pc: "idle", todo: refs(1), toRead: Set() },
      3 -> { kind: "reader", act: 2, pc: "idle", todo: Set(), toRead: Set() },
    ),
    gcs' = GC_IDS.mapBy(_ => { pc: "idle", runs: 0, planned: Set(), ageVictims: Set(), victims: Set() }),
    missedRead' = false,
    stale' = Set(), recent' = Set(),
  }

  pure def canShare(ex: bool): bool = not(ex)

  // ---- tasks ---------------------------------------------------------------

  action task_step(t: int): bool = {
    val k = tasks.get(t)
    val per = LOCK_SCOPE == "per_op"
    any {
      // Writer: take the shared lock (once, or per operation).
      all { k.kind == "writer", k.pc == "idle", canShare(exclusive),
        shared' = shared + 1,
        tasks' = tasks.set(t, { ...k, pc: "writing" }),
        keep_blobs, keep_fresh, keep_entries, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent },

      // Writer: put one blob (LocalCas::put_*), still holding the lock.
      all { k.kind == "writer", k.pc == "writing", k.todo != Set(),
        nondet b = k.todo.oneOf()
        all {
          blobs' = blobs.union(Set(b)), fresh' = fresh.union(Set(b)),
          // per_op: the lock is released after each write
          shared' = if (per) shared - 1 else shared,
          tasks' = tasks.set(t, { ...k, todo: k.todo.exclude(Set(b)),
                                  pc: if (per) "between" else "writing" }),
          keep_entries, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent,
        } },

      // per_op: re-take the lock for the next call.
      all { k.kind == "writer", k.pc == "between", canShare(exclusive),
        shared' = shared + 1,
        tasks' = tasks.set(t, { ...k, pc: "writing" }),
        keep_blobs, keep_fresh, keep_entries, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent },

      // Writer: LocalActionCache::update commits the entry (a fresh
      // modification time: it is in use now), then releases.
      all { k.kind == "writer", k.pc == "writing", k.todo == Set(),
        entries' = entries.union(Set(k.act)),
        stale' = stale.exclude(Set(k.act)),
        recent' = recent.union(Set(k.act)),
        shared' = if (per) shared else shared - 1,
        tasks' = tasks.set(t, { ...k, pc: if (per) "commit_locked" else "done" }),
        keep_blobs, keep_fresh, keep_exclusive, keep_gcs, keep_missedRead },
      all { k.kind == "writer", k.pc == "commit_locked",
        shared' = shared - 1,
        tasks' = tasks.set(t, { ...k, pc: "done" }),
        keep_blobs, keep_fresh, keep_entries, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent },

      // Reader: shared lock, then lookup. A miss ends the transaction.
      all { k.kind == "reader", k.pc == "idle",
        or { not(READ_LOCKED), canShare(exclusive) },
        shared' = if (READ_LOCKED) shared + 1 else shared,
        tasks' = tasks.set(t, { ...k, pc: "lookup" }),
        keep_blobs, keep_fresh, keep_entries, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent },
      all { k.kind == "reader", k.pc == "lookup",
        val hit = entries.contains(k.act)
        // missing_blobs: a hit whose blobs are not all present is a miss.
        val complete = refs(k.act).forall(b => blobs.contains(b))
        val served = hit and complete
        all {
          tasks' = tasks.set(t, if (served) { ...k, pc: "reading", toRead: refs(k.act) }
                                else { ...k, pc: "release" }),
          // A served hit marks the entry as used (LocalActionCache::lookup),
          // inside this transaction. The mark is what the age limit reads.
          recent' = if (served) recent.union(Set(k.act)) else recent,
          stale' = if (served and TOUCH_ON_HIT) stale.exclude(Set(k.act)) else stale,
          keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_gcs, keep_missedRead,
        } },
      // materialize_outputs: read each blob; one that vanished is a failure.
      all { k.kind == "reader", k.pc == "reading", k.toRead != Set(),
        nondet b = k.toRead.oneOf()
        all {
          tasks' = tasks.set(t, { ...k, toRead: k.toRead.exclude(Set(b)) }),
          missedRead' = (missedRead or not(blobs.contains(b))),
          keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_gcs, keep_stale, keep_recent,
        } },
      all { k.kind == "reader", k.pc == "reading", k.toRead == Set(),
        tasks' = tasks.set(t, { ...k, pc: "release" }),
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent },
      all { k.kind == "reader", k.pc == "release",
        shared' = if (READ_LOCKED) shared - 1 else shared,
        tasks' = tasks.set(t, { ...k, pc: "done" }),
        keep_blobs, keep_fresh, keep_entries, keep_exclusive, keep_gcs, keep_missedRead, keep_stale, keep_recent },
    }
  }

  // ---- maintenance ---------------------------------------------------------

  // The blobs no entry that stays on disk names, outside the grace window.
  pure def sweepable(entriesLeft: Set[int], onDisk: Set[int], fresh: Set[int]): Set[int] = {
    val named = entriesLeft.fold(Set(), (acc, a) => acc.union(refs(a)))
    onDisk.filter(b => not(named.contains(b)) and not(fresh.contains(b)))
  }

  action gc_step(g: int): bool = {
    val m = gcs.get(g)
    any {
      // try_lock_cache_exclusively: no waiting; a holder makes it fail.
      all { m.pc == "idle", m.runs < GC_RUNS,
        or { not(GC_LOCKED), and { shared == 0, not(exclusive) } },
        exclusive' = if (GC_LOCKED) true else exclusive,
        gcs' = gcs.set(g, { ...m, pc: "snapshot", runs: m.runs + 1 }),
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_tasks, keep_missedRead, keep_stale, keep_recent },

      // Index entries and blobs; choose what to evict. Size: any subset.
      // Age: a subset of the stale entries. Then the first phase begins: the
      // entries (the code) or the blobs (the ENTRIES_FIRST = false mutation).
      all { m.pc == "snapshot",
        nondet bySize = entries.powerset().oneOf()
        nondet byAge = stale.intersect(entries).powerset().oneOf()
        val planned = bySize.union(byAge)
        all {
          gcs' = gcs.set(g, { ...m, planned: planned, ageVictims: byAge,
                              pc: if (ENTRIES_FIRST) "evict" else "sweep",
                              victims: if (ENTRIES_FIRST) Set()
                                       else sweepable(entries.exclude(planned), blobs, fresh) }),
          keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_missedRead, keep_stale, keep_recent,
        } },

      // Delete one planned entry (remove_file on ac/...).
      all { m.pc == "evict", m.planned != Set(),
        nondet a = m.planned.oneOf()
        all {
          entries' = entries.exclude(Set(a)),
          gcs' = gcs.set(g, { ...m, planned: m.planned.exclude(Set(a)) }),
          keep_blobs, keep_fresh, keep_shared, keep_exclusive, keep_tasks, keep_missedRead, keep_stale, keep_recent,
        } },
      // The entries are gone (or, blobs first, this is the second phase):
      // the blob sweep begins from what is on disk now.
      all { m.pc == "evict", m.planned == Set(), ENTRIES_FIRST,
        gcs' = gcs.set(g, { ...m, pc: "sweep",
                            victims: sweepable(entries, blobs, fresh) }),
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_missedRead, keep_stale, keep_recent },
      // The time limit reached the entry phase: the entries not yet deleted
      // stay, and so do the blobs they name. The sweep goes on without them.
      all { m.pc == "evict", m.planned != Set(), ENTRIES_FIRST,
        gcs' = gcs.set(g, { ...m, planned: Set(), pc: "sweep",
                            victims: sweepable(entries, blobs, fresh) }),
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_missedRead, keep_stale, keep_recent },

      // Sweep: delete one victim at a time, from the snapshot.
      all { m.pc == "sweep", m.victims != Set(),
        nondet b = m.victims.oneOf()
        all {
          blobs' = blobs.exclude(Set(b)),
          gcs' = gcs.set(g, { ...m, victims: m.victims.exclude(Set(b)) }),
          keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_missedRead, keep_stale, keep_recent,
        } },
      // Blobs first (mutation): then the entries.
      all { m.pc == "sweep", m.victims == Set(), not(ENTRIES_FIRST),
        gcs' = gcs.set(g, { ...m, pc: "evict" }),
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_missedRead, keep_stale, keep_recent },
      // Done: release the lock.
      all { m.pc == "sweep", m.victims == Set(), ENTRIES_FIRST,
        gcs' = gcs.set(g, { ...m, pc: "idle", planned: Set(), ageVictims: Set() }),
        exclusive' = if (GC_LOCKED) false else exclusive,
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_tasks, keep_missedRead, keep_stale, keep_recent },
      all { m.pc == "evict", m.planned == Set(), not(ENTRIES_FIRST),
        gcs' = gcs.set(g, { ...m, pc: "idle", planned: Set(), ageVictims: Set() }),
        exclusive' = if (GC_LOCKED) false else exclusive,
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_tasks, keep_missedRead, keep_stale, keep_recent },

      // The process dies, or the time limit ends the pass, between any two
      // steps: the operating system drops the lock, the rest is not done.
      all { m.pc != "idle",
        gcs' = gcs.set(g, { ...m, pc: "idle", planned: Set(), ageVictims: Set(), victims: Set() }),
        exclusive' = if (GC_LOCKED) false else exclusive,
        keep_blobs, keep_fresh, keep_entries, keep_shared, keep_tasks, keep_missedRead, keep_stale, keep_recent },
    }
  }

  // Time passes: every entry on disk is now older than the age limit by its
  // modification time, and none has been used since. The grace window of
  // every blob ends.
  action tick = all {
    fresh' = Set(),
    stale' = entries,
    recent' = Set(),
    keep_blobs, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_gcs, keep_missedRead,
  }

  action quiescent = all {
    TASK_IDS.forall(t => tasks.get(t).pc == "done"),
    GC_IDS.forall(g => gcs.get(g).runs == GC_RUNS and gcs.get(g).pc == "idle"),
    keep_blobs, keep_fresh, keep_entries, keep_shared, keep_exclusive, keep_tasks, keep_gcs, keep_missedRead, keep_stale, keep_recent,
  }

  action step = any {
    nondet t = TASK_IDS.oneOf()
    task_step(t),
    nondet g = GC_IDS.oneOf()
    gc_step(g),
    tick,
    quiescent,
  }

  // ---- properties ----------------------------------------------------------

  // A committed action entry names only blobs on disk: a later hit never
  // finds the cache holding less than the entry promises. This holds between
  // any two deletions of a pass, so a pass may stop anywhere.
  val noDanglingEntry = entries.forall(a => refs(a).forall(b => blobs.contains(b)))

  // A hit that passed missing_blobs never fails mid-materialization.
  val noMissedRead = not(missedRead)

  // The lock is exclusive: never a shared holder beside maintenance.
  val lockExcludes = not(exclusive and shared > 0)

  // Two maintenance passes never run at once: at most one is past its start.
  val onePassAtATime =
    GC_IDS.filter(g => gcs.get(g).pc != "idle").size() <= 1

  // An age pass never evicts an entry that was used since the age limit last
  // elapsed: the pass reads the entry's modification time, so a hit must have
  // refreshed it.
  val ageSparesRecentUse =
    GC_IDS.forall(g => gcs.get(g).ageVictims.intersect(recent) == Set())

  val safety = and { noDanglingEntry, noMissedRead, lockExcludes, onePassAtATime,
                     ageSparesRecentUse }

  // ---- witnesses (each expected to be VIOLATED) ----------------------------

  // Non-vacuity: a reader can get a hit, GC can delete a blob, an age pass can
  // choose a victim, and a pass can be cut off with entries left to delete.
  val neverHit = TASK_IDS.forall(t => tasks.get(t).pc != "reading")
  val neverSweeps = GC_IDS.forall(g => not(gcs.get(g).pc == "sweep" and gcs.get(g).victims != Set()))
  val neverAgeEvicts = GC_IDS.forall(g => gcs.get(g).ageVictims == Set())
}
