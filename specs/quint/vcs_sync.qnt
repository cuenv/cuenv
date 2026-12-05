// -*- mode: Bluespec; -*-
//
// `cuenv sync vcs` writing dependencies and cuenv.lock, interrupted at any
// point (crates/cuenv/src/commands/sync/providers/vcs/vcs_sync_provider.rs,
// materialization.rs, crates/manifest/src/lockfile.rs).
//
// The write mode runs these steps, and a crash (Ctrl-C, kill, power loss) can
// land between any two of them:
//   1. prepare: for every dependency, refuse unless its checkout is owned
//      (`ensure_replaceable_target`: the ownership marker names the commit the
//      lockfile entry says), then fetch the new commit into a temp directory;
//   2. prune the dependencies no longer declared;
//   3. install each dependency: rename the old checkout aside, rename the
//      prepared one into place (its marker names the new commit);
//   4. save cuenv.lock (a temp file, then a rename: one atomic step).
//
// Two dependencies, A and B, each locked at version 1 and now wanted at 2.
// A checkout is absent (0) or carries a marker naming a version.
//
// The property is recoverability: from every state a crash can leave, the
// next `cuenv sync vcs` is not refused by step 1. A checkout whose marker
// names the version the sync is about to install is the one an interrupted
// sync leaves behind; refusing it ("ownership marker 2, expected 1") strands
// the project until someone deletes the checkout by hand.
//
// Check (about 1 s):
//   quint verify vcs_sync.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// Mutation: ACCEPT_WANTED = false restores the check that only accepts the
// marker the lockfile names; `recoverable` then fails after one install and a
// crash before the lockfile save.
//
// Not modelled: two syncs at once (autosync and a manual run) share no lock;
// local edits (the dirty-checkout refusal); gitignore updates.
//
// Model checking of a finite instance, not a proof for all sizes.
module vcs_sync {

  pure val DEPS = Set(1, 2)
  pure val WANTED = 2
  pure val OLD = 1
  pure val RUNS = 3

  // true: the prepare step also accepts a checkout whose marker names the
  // version being installed (an earlier sync was interrupted after it).
  pure val ACCEPT_WANTED = true

  var marker: int -> int      // dependency -> marker version, 0: no checkout
  var lock: int -> int        // dependency -> version in cuenv.lock
  var runPc: str              // idle | prepared | installed1 | installed2 | saved
  var refused: bool           // a sync was refused at the prepare step
  var runs: int

  action init = all {
    marker' = DEPS.mapBy(_ => OLD),
    lock' = DEPS.mapBy(_ => OLD),
    runPc' = "idle", refused' = false, runs' = 0,
  }

  pure def owned(m: int, l: int): bool =
    m == 0 or m == l or (ACCEPT_WANTED and m == WANTED)

  // Step 1.
  action prepare = all {
    runPc == "idle", runs < RUNS,
    val ok = DEPS.forall(d => owned(marker.get(d), lock.get(d)))
    all {
      runPc' = if (ok) "prepared" else "idle",
      refused' = (refused or not(ok)),
      runs' = runs + 1,
      marker' = marker, lock' = lock,
    } }

  // Step 3, one dependency at a time (dependency 1 then 2).
  action install1 = all {
    runPc == "prepared",
    marker' = marker.set(1, WANTED), runPc' = "installed1",
    lock' = lock, refused' = refused, runs' = runs }
  action install2 = all {
    runPc == "installed1",
    marker' = marker.set(2, WANTED), runPc' = "installed2",
    lock' = lock, refused' = refused, runs' = runs }

  // Step 4.
  action save = all {
    runPc == "installed2",
    lock' = DEPS.mapBy(_ => WANTED), runPc' = "saved",
    marker' = marker, refused' = refused, runs' = runs }

  // The process dies: whatever is on disk stays, the next run starts over.
  action crash = all {
    runPc != "idle" and runPc != "saved",
    runPc' = "idle",
    marker' = marker, lock' = lock, refused' = refused, runs' = runs }

  action quiescent = all {
    runPc == "saved" or runs == RUNS,
    marker' = marker, lock' = lock, runPc' = runPc, refused' = refused, runs' = runs }

  action step = any { prepare, install1, install2, save, crash, quiescent }

  // ---- properties ----------------------------------------------------------

  // No state a crash leaves refuses the next sync.
  val recoverable = not(refused)

  // A finished sync leaves the lockfile and every checkout agreeing.
  val finishedConsistent =
    runPc == "saved" implies DEPS.forall(d => marker.get(d) == WANTED and lock.get(d) == WANTED)

  val safety = and { recoverable, finishedConsistent }

  // ---- witnesses (each expected to be VIOLATED) ----------------------------

  // Non-vacuity: a sync can finish, and a crash can leave a half-installed
  // tree behind.
  val neverFinishes = runPc != "saved"
  val neverHalfInstalled =
    not(runPc == "idle" and marker.get(1) == WANTED and lock.get(1) == OLD)
}
