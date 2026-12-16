// -*- mode: Bluespec; -*-
//
// An apply that runs independent operations at the same time and writes their
// state together, as the code does:
// - crates/infrastructure/src/engine/infrastructure_engine.rs: `execute`,
//   `concurrent_batch` (which operations may share a batch), `run_batch`, and
//   the apply step (marker -> ApplyResourceChange -> record and marker
//   removal in one transaction).
// - crates/infrastructure/src/state/object/store/object_state_store.rs:
//   `commit`: transactions that queue while a write waits for its turn go
//   out in the next single conditional write, each with its own outcome.
//
// One run holds the lock (object_state_cas.qnt checks the lock and the
// conditional write; infrastructure_changes.qnt checks one address's marker,
// call and record, and the unrecorded files). What this adds is what several
// operations of one run do to each other through one document:
// - A transaction is a marker write or a settle (the record and the removal
//   of the marker, together). Every transaction queued when a write starts
//   is in it; the write is one outcome for all of them: written, not
//   written, or written with a lost answer (the callers see an error).
// - An operation starts only when everything it depends on is recorded
//   (the batch holds operations none of which waits for another).
// - An operation calls the provider only after its marker write answered
//   ok. The provider may fail, or apply and lose its answer.
// - A settle whose write is not known to have succeeded saves the record to
//   a local file (unrecorded.rs); a run may also crash with calls in flight.
//
// Resources 1 and 2 are independent; resource 3 is configured to depend on
// resource 1.
//
// Check (TLC explores every reachable state of this instance):
//   quint verify apply_batches.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// Mutation switches (constants below); each should make `safety` fail:
// - BARRIER = false: an operation starts without waiting for its
//   dependencies to be recorded; the provider is called for a resource
//   whose prerequisite does not exist in the state.
// - MARKER = false: no marker before the call; a crash (or a failed settle
//   with its file lost) leaves a live object nobody knows about.
// - ONE_WRITE_SETTLE = false: the record and the removal of the marker are
//   separate writes; a record can sit beside a marker that nothing clears
//   if the run ends between them.
//
// This is model checking of a finite instance, not a proof for all sizes.
module apply_batches {

  // ---- parameters ---------------------------------------------------------

  pure val RESOURCES = Set(1, 2, 3)
  pure val FAULTS = 3
  pure val CRASHES = 1

  // Mutation switches. The first value is the code as it is.
  pure val BARRIER = true
  pure val MARKER = true
  pure val ONE_WRITE_SETTLE = true

  // Resource 3 is configured to depend on resource 1.
  pure def dependsOn(x: int): Set[int] = if (x == 3) Set(1) else Set()

  // ---- state --------------------------------------------------------------

  // Where each operation is:
  //   idle -> markQueued -> marked -> called -> settleQueued -> done
  // plus clearQueued when the settle is not one write (ONE_WRITE_SETTLE =
  // false), and failed, which is final.
  var pc: int -> str
  var rec: Set[int]        // records in the state document
  var mark: Set[int]       // in-flight markers in the state document
  var world: Set[int]      // live provider objects
  var saved: Set[int]      // changes saved to the local unrecorded directory
  var budget: { faults: int, crashes: int }

  action init = all {
    pc' = RESOURCES.mapBy(_ => "idle"),
    rec' = Set(),
    mark' = Set(),
    world' = Set(),
    saved' = Set(),
    budget' = { faults: FAULTS, crashes: CRASHES },
  }

  // What a store write or provider call did: "ok", "err" (not applied) or
  // "lost" (applied, but the caller saw an error). Failures spend a fault.
  pure val OUTCOMES = Set("ok", "err", "lost")
  pure def cost(outcome: str): int = if (outcome == "ok") 0 else 1
  pure def applies(outcome: str): bool = outcome != "err"

  // The operations whose transaction is waiting for a write.
  def queued(kind: str): Set[int] = RESOURCES.filter(x => pc.get(x) == kind)

  // ---- steps --------------------------------------------------------------

  // An operation starts: its marker transaction queues.
  action start(x: int): bool = all {
    pc.get(x) == "idle",
    or { not(BARRIER), dependsOn(x).forall(d => rec.contains(d)) },
    pc' = pc.set(x, if (MARKER) "markQueued" else "marked"),
    rec' = rec, mark' = mark, world' = world, saved' = saved, budget' = budget,
  }

  // One write takes every queued transaction. All of them see its outcome.
  action flush(outcome: str): bool = {
    val marking = queued("markQueued")
    val settling = queued("settleQueued")
    val clearing = queued("clearQueued")
    all {
      marking != Set() or settling != Set() or clearing != Set(),
      budget.faults >= cost(outcome),
      if (applies(outcome)) all {
        rec' = rec.union(settling),
        mark' = mark.union(marking)
                    .exclude(if (ONE_WRITE_SETTLE) settling else Set())
                    .exclude(clearing),
      } else all {
        rec' = rec, mark' = mark,
      },
      // Every caller sees the outcome. A marker or settle that was not
      // answered ok ends its operation; a settle then saves its record.
      pc' = RESOURCES.mapBy(x =>
        if (marking.contains(x)) (if (outcome == "ok") "marked" else "failed")
        else if (settling.contains(x))
          (if (outcome == "ok") (if (ONE_WRITE_SETTLE) "done" else "clearQueued") else "failed")
        else if (clearing.contains(x)) (if (outcome == "ok") "done" else "failed")
        else pc.get(x)),
      saved' = if (outcome == "ok") saved else saved.union(settling),
      world' = world,
      budget' = { ...budget, faults: budget.faults - cost(outcome) },
    }
  }

  // The provider is called, once the marker is written.
  action call(x: int, outcome: str): bool = all {
    pc.get(x) == "marked",
    budget.faults >= cost(outcome),
    world' = if (applies(outcome)) world.union(Set(x)) else world,
    pc' = pc.set(x, if (outcome == "ok") "called" else "failed"),
    rec' = rec, mark' = mark, saved' = saved,
    budget' = { ...budget, faults: budget.faults - cost(outcome) },
  }

  // The call returned: the settle transaction queues.
  action settle(x: int): bool = all {
    pc.get(x) == "called",
    pc' = pc.set(x, "settleQueued"),
    rec' = rec, mark' = mark, world' = world, saved' = saved, budget' = budget,
  }

  // The process dies with operations in flight: nothing is saved.
  action crash = all {
    budget.crashes > 0,
    RESOURCES.exists(x => Set("markQueued", "marked", "called", "settleQueued", "clearQueued").contains(pc.get(x))),
    pc' = RESOURCES.mapBy(x =>
      if (Set("idle", "done", "failed").contains(pc.get(x))) pc.get(x) else "failed"),
    budget' = { ...budget, crashes: budget.crashes - 1 },
    rec' = rec, mark' = mark, world' = world, saved' = saved,
  }

  action quiescent = all {
    RESOURCES.forall(x => Set("done", "failed").contains(pc.get(x))),
    pc' = pc, rec' = rec, mark' = mark, world' = world, saved' = saved, budget' = budget,
  }

  action step = any {
    nondet x = RESOURCES.oneOf()
    nondet outcome = OUTCOMES.oneOf()
    any { start(x), call(x, outcome), settle(x) },
    nondet outcome = OUTCOMES.oneOf()
    flush(outcome),
    crash,
    quiescent,
  }

  // ---- properties ---------------------------------------------------------

  // A live object is accounted for: it is recorded, a marker blocks every
  // plan until someone resolves it, its change is saved locally, or its
  // operation is still on its way to recording it.
  val noOrphan = world.forall(x => or {
    rec.contains(x),
    mark.contains(x),
    saved.contains(x),
    Set("called", "settleQueued").contains(pc.get(x)),
  })

  // The provider is never called for a resource whose prerequisite is not
  // in the state.
  val dependencyFirst = world.forall(x => dependsOn(x).forall(d => rec.contains(d)))

  // A recorded change leaves no marker behind: they go in one write, so
  // the end of the run cannot fall between them.
  val noBoth = rec.forall(x => not(mark.contains(x)))

  val safety = and { noOrphan, dependencyFirst, noBoth }

  // Reachability, expected to FAIL: shows the model reaches the paths the
  // invariants are about.
  val neverTogether = not(RESOURCES.exists(x => pc.get(x) == "markQueued" and
                                               RESOURCES.exists(y => y != x and pc.get(y) == "markQueued")))
  val neverSettledTogether = not(RESOURCES.exists(x => pc.get(x) == "settleQueued" and
                                               RESOURCES.exists(y => y != x and pc.get(y) == "settleQueued")))
  val neverSaved = saved == Set()
  val neverAllDone = not(RESOURCES.forall(x => pc.get(x) == "done"))
}
