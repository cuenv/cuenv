// -*- mode: Bluespec; -*-
//
// Task locks: tasks that name the same `lock` never run at once, and a task
// that waited does not repeat work the holder just did
// (crates/task-exec/src/task_lock.rs, crates/task-exec/src/executor.rs).
//
// The protocol under test, for one lock name:
//   - the lock is an operating-system file lock; a task asks for it without
//     blocking and polls until it is free;
//   - a task takes it only after its own cache lookup missed, so a cached
//     task never waits;
//   - once it holds the lock it looks the cache up AGAIN: the holder it
//     waited for may have recorded exactly the result it needs;
//   - the lock is released after the outputs are projected and the result is
//     recorded, not before;
//   - the kernel drops the lock when the holder dies, wherever it died.
//
// Three runs name the lock. Runs 1 and 2 are the same action (two terminals
// running the same task); run 3 is a different action. Any run may crash at
// any point before it finishes.
//
// Abstractions:
// - Cache lookups and the record are single steps: the local cache's own
//   transaction is modelled in cache_maintenance.qnt and task_cache.qnt.
// - A crash can leave a daemon or container the task started running
//   (documented limit: the lock names the task cuenv started, not what it
//   left running); the model only asks that the lock itself does not outlive
//   its holder.
//
// Check (about 1 s):
//   quint verify task_locks.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// Mutations (the invariant should fail):
// - RECHECK = false: take the lock after the one cache check and run: a
//   waiter repeats the holder's work (`noRedundantWork`).
// - RELEASE = "before_record": release when the process ends, before the
//   result is recorded: the next task takes the lock, finds nothing cached
//   and repeats the work (`noRedundantWork`, `oneHolder`).
// - DEATH = "pidfile": the lock is a record that only its owner removes, as a
//   pid file would be: a holder that dies blocks everyone after it
//   (`noDeadHolder`).
//
// Model checking of a finite instance, not a proof for all sizes.
module task_locks {

  pure val RECHECK = true
  pure val RELEASE = "after_record"
  pure val DEATH = "kernel"

  pure val RUNS = Set(1, 2, 3)

  pure def actionOf(r: int): int = if (r == 3) 2 else 1

  type Run = {
    pc: str,    // start | wait | locked | running | recording | done | dead
  }

  var runs: int -> Run
  var holder: int          // 0: the lock is free
  var cache: Set[int]      // actions with a recorded result
  var executed: Set[int]   // runs that started their process
  var recheckHits: Set[int] // runs served from the cache after they got the lock

  action init = all {
    runs' = RUNS.mapBy(_ => { pc: "start" }),
    holder' = 0, cache' = Set(), executed' = Set(), recheckHits' = Set(),
  }

  // The first look at the cache, before any lock.
  action lookup(r: int): bool = all {
    runs.get(r).pc == "start",
    runs' = runs.set(r, { pc: if (cache.contains(actionOf(r))) "done" else "wait" }),
    holder' = holder, cache' = cache, executed' = executed, recheckHits' = recheckHits,
  }

  // try_lock succeeded.
  action take(r: int): bool = all {
    runs.get(r).pc == "wait",
    holder == 0,
    holder' = r,
    runs' = runs.set(r, { pc: "locked" }),
    cache' = cache, executed' = executed, recheckHits' = recheckHits,
  }

  // The look at the cache after the lock was won.
  action recheck(r: int): bool = all {
    runs.get(r).pc == "locked",
    if (RECHECK and cache.contains(actionOf(r))) all {
      runs' = runs.set(r, { pc: "done" }),
      holder' = 0,
      recheckHits' = recheckHits.union(Set(r)),
      executed' = executed,
    } else all {
      runs' = runs.set(r, { pc: "running" }),
      holder' = holder,
      recheckHits' = recheckHits,
      executed' = executed.union(Set(r)),
    },
    cache' = cache,
  }

  // The process ended and its outputs are collected.
  action finish(r: int): bool = all {
    runs.get(r).pc == "running",
    runs' = runs.set(r, { pc: "recording" }),
    holder' = if (RELEASE == "before_record" and holder == r) 0 else holder,
    cache' = cache, executed' = executed, recheckHits' = recheckHits,
  }

  // Outputs projected, result recorded, lock released.
  action record(r: int): bool = all {
    runs.get(r).pc == "recording",
    runs' = runs.set(r, { pc: "done" }),
    cache' = cache.union(Set(actionOf(r))),
    holder' = if (holder == r) 0 else holder,
    executed' = executed, recheckHits' = recheckHits,
  }

  // The process dies anywhere before it is done.
  action crash(r: int): bool = all {
    runs.get(r).pc != "done",
    runs.get(r).pc != "dead",
    runs' = runs.set(r, { pc: "dead" }),
    holder' = if (DEATH == "kernel" and holder == r) 0 else holder,
    cache' = cache, executed' = executed, recheckHits' = recheckHits,
  }

  action step = any {
    nondet r = RUNS.oneOf()
    any { lookup(r), take(r), recheck(r), finish(r), record(r), crash(r) },
  }

  pure def holding(rs: int -> Run, r: int): bool =
    val pc = rs.get(r).pc
    pc == "locked" or pc == "running" or pc == "recording"

  // At most one run is between taking the lock and recording its result.
  val oneHolder = RUNS.filter(r => holding(runs, r)).size() <= 1

  // The lock names a run that is still in the protocol.
  val holderIsActive = holder == 0 or holding(runs, holder)

  // A dead process never keeps the lock.
  val noDeadHolder = holder == 0 or runs.get(holder).pc != "dead"

  // Two runs of one action both start their process only when the earlier
  // one died before it recorded the result.
  val noRedundantWork = RUNS.forall(r => RUNS.forall(s =>
    (r != s and actionOf(r) == actionOf(s) and executed.contains(r) and executed.contains(s))
      implies (runs.get(r).pc == "dead" or runs.get(s).pc == "dead")))

  val safety = and { oneHolder, holderIsActive, noDeadHolder, noRedundantWork }

  // Witnesses: each is violated, which shows the model reaches the case.
  // A waiter that is served from the cache after it got the lock.
  val neverRecheckHit = recheckHits == Set()
  // A run that waits while another holds the lock.
  val neverWaits = RUNS.forall(r => not(runs.get(r).pc == "wait" and holder != 0))
  // A run that executes after another run died holding the lock.
  val neverTakesOver = not(RUNS.exists(r => runs.get(r).pc == "running"
    and RUNS.exists(s => runs.get(s).pc == "dead" and executed.contains(s))))
}
