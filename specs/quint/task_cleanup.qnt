// -*- mode: Bluespec; -*-
//
// Task cleanup: a task can name `cleanup` tasks that run after it finishes,
// whether it passed, failed, timed out or was interrupted
// (crates/task-exec/src/graph_walk.rs, crates/task-exec/src/interrupt.rs).
//
// The protocol under test, for one cleanup task C:
//   - C runs once, after every task that names it has ended: passed, failed,
//     timed out, been skipped or been cancelled. Never before the last of
//     them, so a task still using what C tears down is not cut off;
//   - C runs when any task that names it, or anything upstream of one, has
//     started. A task skipped because a sibling dependency failed must still
//     tear down what an earlier dependency set up. When nothing upstream ever
//     started (the run stopped before reaching it) there is nothing to clean,
//     and C does not run;
//   - tasks that depend on a task that names C start after C has ended, so a
//     later task can reuse the port C frees;
//   - C ignores the run's failure policy: it runs after a failure under
//     fail-fast and under continue-on-error alike;
//   - the first interrupt stops the running tasks, then runs the cleanup that
//     is due; a second interrupt skips what is left.
//
// The graph: task 0 sets something up; tasks 1 and 2 depend on 0 and both
// name the cleanup C; task 3 depends on task 1 and waits for C.
//
// Abstractions:
// - A task's run, its process group's termination and C's own run are single
//   steps with an outcome. A timeout is a failure; the 5 s kill threshold per
//   cleanup is not modelled.
// - Which tasks may run at the same time is not modelled; any order of the
//   enabled steps is allowed, which covers the walk's levels.
//
// Check (about 2 s):
//   quint verify task_cleanup.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// Mutations (the invariant should fail):
// - SKIP_ON_FAILURE = true: C is skipped when a task that names it failed
//   (`runsWhenDue`).
// - EARLY = true: C may start while a task that names it is still running
//   (`afterTheLastUser`).
// - NO_START_CHECK = true: C runs even when nothing upstream started
//   (`onlyWhenSomethingStarted`).
// - DEPENDENTS_WAIT = false: a task that depends on a user of C starts without
//   waiting for C (`dependentsWait`).
//
// Model checking of a finite instance, not a proof for all sizes.
module task_cleanup {

  pure val SKIP_ON_FAILURE = false
  pure val EARLY = false
  pure val NO_START_CHECK = false
  pure val DEPENDENTS_WAIT = true

  pure val TASKS = Set(0, 1, 2, 3)
  pure val USERS = Set(1, 2)

  // What each task depends on (not counting the wait for C).
  pure def depsOf(t: int): Set[int] =
    if (t == 1 or t == 2) Set(0) else if (t == 3) Set(1) else Set()

  // Everything upstream of a user, itself included.
  pure def upstreamOfUsers: Set[int] = Set(0, 1, 2)

  // pending | running | ok | failed | skipped | cancelled
  var st: int -> str
  var started: Set[int]
  // waiting | running | ok | failed | off | cancelled
  var cleanup: str
  var cleanupRuns: int
  var cont: bool         // continue-on-error
  var aborted: bool      // a failure under fail-fast stopped the walk
  var interrupted: bool
  var second: bool
  // Ghost state: what a mutation would break.
  var early: bool        // C started while a user was still pending or running
  var dependentEarly: bool // task 3 started before C ended

  pure def ended(s: str): bool =
    s == "ok" or s == "failed" or s == "skipped" or s == "cancelled"

  pure def cleanupEnded(c: str): bool =
    c == "ok" or c == "failed" or c == "off" or c == "cancelled"

  action init = {
    nondet continueOnError = Set(true, false).oneOf()
    all {
      st' = TASKS.mapBy(_ => "pending"),
      started' = Set(),
      cleanup' = "waiting",
      cleanupRuns' = 0,
      cont' = continueOnError,
      aborted' = false,
      interrupted' = false,
      second' = false,
      early' = false,
      dependentEarly' = false,
    }
  }

  action unchanged = all {
    st' = st, started' = started, cleanup' = cleanup, cleanupRuns' = cleanupRuns,
    cont' = cont, aborted' = aborted, interrupted' = interrupted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  pure def depsOk(s: int -> str, t: int): bool =
    depsOf(t).forall(d => s.get(d) == "ok")

  action startTask(t: int): bool = all {
    st.get(t) == "pending",
    not(aborted), not(interrupted),
    depsOk(st, t),
    // Task 3 follows a user of C, so it waits for C.
    (not(DEPENDENTS_WAIT) or t != 3 or cleanupEnded(cleanup)),
    st' = st.set(t, "running"),
    started' = started.union(Set(t)),
    dependentEarly' = (dependentEarly or (t == 3 and not(cleanupEnded(cleanup)))),
    cleanup' = cleanup, cleanupRuns' = cleanupRuns, cont' = cont,
    aborted' = aborted, interrupted' = interrupted, second' = second,
    early' = early,
  }

  action finishTask(t: int, res: str): bool = all {
    st.get(t) == "running",
    (res == "ok" or res == "failed"),
    st' = st.set(t, res),
    aborted' = (aborted or (res == "failed" and not(cont))),
    started' = started, cleanup' = cleanup, cleanupRuns' = cleanupRuns, cont' = cont,
    interrupted' = interrupted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  // Under continue-on-error a task whose dependency did not pass is skipped.
  action skipTask(t: int): bool = all {
    st.get(t) == "pending",
    not(aborted), not(interrupted),
    depsOf(t).exists(d => st.get(d) == "failed" or st.get(d) == "skipped" or st.get(d) == "cancelled"),
    st' = st.set(t, "skipped"),
    started' = started, cleanup' = cleanup, cleanupRuns' = cleanupRuns, cont' = cont,
    aborted' = aborted, interrupted' = interrupted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  // After a fail-fast failure or an interrupt, what is left stops: running
  // tasks are cancelled (their process groups terminated), pending ones
  // never start.
  action settle: bool = all {
    aborted or interrupted,
    TASKS.exists(t => st.get(t) == "pending" or st.get(t) == "running"),
    st' = TASKS.mapBy(t =>
      if (st.get(t) == "pending") "skipped"
      else if (st.get(t) == "running") "cancelled"
      else st.get(t)),
    started' = started, cleanup' = cleanup, cleanupRuns' = cleanupRuns, cont' = cont,
    aborted' = aborted, interrupted' = interrupted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  action interrupt: bool = all {
    not(interrupted),
    not(cleanupEnded(cleanup)),
    interrupted' = true,
    st' = st, started' = started, cleanup' = cleanup, cleanupRuns' = cleanupRuns,
    cont' = cont, aborted' = aborted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  // A second signal skips what is left: a running cleanup is cancelled and a
  // waiting one never runs.
  action secondInterrupt: bool = all {
    interrupted, not(second),
    not(cleanupEnded(cleanup)),
    second' = true,
    cleanup' = if (cleanup == "running") "cancelled" else "off",
    st' = TASKS.mapBy(t =>
      if (st.get(t) == "pending") "skipped"
      else if (st.get(t) == "running") "cancelled"
      else st.get(t)),
    started' = started, cleanupRuns' = cleanupRuns, cont' = cont,
    aborted' = aborted, interrupted' = interrupted,
    early' = early, dependentEarly' = dependentEarly,
  }

  val upstreamStartedNow: bool = upstreamOfUsers.exists(u => started.contains(u))

  pure def usersEnded(s: int -> str): bool = USERS.forall(u => ended(s.get(u)))
  pure def usersFailed(s: int -> str): bool = USERS.exists(u => s.get(u) == "failed")

  // C is decided once every task that names it has ended: it runs when
  // something upstream started ...
  action startCleanup: bool = all {
    cleanup == "waiting",
    not(second),
    (usersEnded(st) or EARLY),
    (upstreamStartedNow or NO_START_CHECK),
    not(SKIP_ON_FAILURE and usersFailed(st)),
    cleanup' = "running",
    cleanupRuns' = cleanupRuns + 1,
    early' = (early or not(usersEnded(st))),
    st' = st, started' = started, cont' = cont, aborted' = aborted,
    interrupted' = interrupted, second' = second, dependentEarly' = dependentEarly,
  }

  // ... and is dropped when nothing did (or, as a mutation, a user failed).
  action dropCleanup: bool = all {
    cleanup == "waiting",
    not(second),
    (usersEnded(st) or EARLY),
    ((not(upstreamStartedNow) and not(NO_START_CHECK)) or (SKIP_ON_FAILURE and usersFailed(st))),
    cleanup' = "off",
    st' = st, started' = started, cleanupRuns' = cleanupRuns, cont' = cont,
    aborted' = aborted, interrupted' = interrupted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  action finishCleanup(res: str): bool = all {
    cleanup == "running",
    (res == "ok" or res == "failed"),
    cleanup' = res,
    st' = st, started' = started, cleanupRuns' = cleanupRuns, cont' = cont,
    aborted' = aborted, interrupted' = interrupted, second' = second,
    early' = early, dependentEarly' = dependentEarly,
  }

  // Every task has ended and C has been decided and has ended.
  val done: bool =
    TASKS.forall(t => ended(st.get(t))) and cleanupEnded(cleanup)


  action step: bool = any {
    {
      nondet t = TASKS.oneOf()
      startTask(t)
    },
    {
      nondet t = TASKS.oneOf()
      nondet res = Set("ok", "failed").oneOf()
      finishTask(t, res)
    },
    {
      nondet t = TASKS.oneOf()
      skipTask(t)
    },
    settle,
    interrupt,
    secondInterrupt,
    startCleanup,
    dropCleanup,
    {
      nondet res = Set("ok", "failed").oneOf()
      finishCleanup(res)
    },
    // The run is over.
    all { done, unchanged },
  }

  // C runs at most once.
  val runsOnce: bool = cleanupRuns <= 1

  // C never starts while a task that names it is pending or running.
  val afterTheLastUser: bool = not(early)

  // C is not skipped because something failed: when a run ends without a
  // second interrupt and something upstream started, C ran.
  val runsWhenDue: bool =
    (done and not(second) and upstreamStartedNow) implies cleanupRuns == 1

  // C does not run when nothing upstream of its users started.
  val onlyWhenSomethingStarted: bool =
    (cleanupRuns > 0) implies upstreamStartedNow

  // A task that depends on a user of C starts after C ended.
  val dependentsWait: bool = not(dependentEarly)

  // A cancelled cleanup only comes from the second interrupt.
  val cancelledOnlyBySecond: bool = (cleanup == "cancelled") implies second

  val safety: bool = and {
    runsOnce, afterTheLastUser, runsWhenDue, onlyWhenSomethingStarted,
    dependentsWait, cancelledOnlyBySecond,
  }

  // Witnesses: each should be reported as violated, which shows the state is
  // reachable.
  val neverCleansAfterFailure: bool =
    not(cleanupRuns == 1 and USERS.exists(u => st.get(u) == "failed") and cleanupEnded(cleanup))
  val neverSkipsTheCleanup: bool =
    not(done and cleanup == "off" and not(upstreamStartedNow) and TASKS.forall(t => st.get(t) == "skipped"))
  val neverCleansAfterInterrupt: bool =
    not(interrupted and cleanup == "ok" and TASKS.exists(t => st.get(t) == "cancelled"))
  val neverFailsToClean: bool = not(cleanup == "failed")
  val neverCleansAfterASkippedUser: bool =
    not(cleanupRuns == 1 and USERS.exists(u => st.get(u) == "skipped") and started.contains(0))
}
