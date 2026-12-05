// -*- mode: Bluespec; -*-
//
// Service sessions: who owns `.cuenv/run/<project-hash>/` while `cuenv up`
// controllers start, crash and shut down, and `cuenv down` asks the owner
// to stop (crates/services/src/session.rs, crates/services/src/controller.rs).
//
// Two `cuenv up` controllers (1 and 2) race to own one project. An unrelated
// process (3) lives on the machine. Controllers may crash at any time, which
// leaves `session.json` behind, and the operating system may then give a
// dead controller's PID to the unrelated process. One operator runs
// `cuenv down` (it reads `session.json`, probes the PID, signals it).
//
// LOCKING selects the ownership protocol:
// - "flock": the controller takes an exclusive, non-blocking advisory lock
//   on `session.lock` before it touches anything else and holds it until it
//   exits; the kernel drops it when the process dies. A live session is one
//   whose lock is held. `down` signals the process that holds the lock.
//   Modelled: `down` checks the lock and signals its holder as one step, as
//   a pidfd opened under the lock would; a bare `kill(pid)` after the check
//   would leave a window as wide as one PID reuse.
// - "pid": ownership is `session.json` plus `kill(pid, 0)`. Exists-check,
//   stale cleanup and the write are separate file operations. This is the
//   code before the lock was added.
//
// Check (about 1 s):
//   quint verify service_session.qnt --backend=tlc --tlc-config=tlc.json --invariants safety
//
// With LOCKING = "pid", `safety` fails three ways:
// - two controllers run at once: both found no session.json, or both found a
//   stale one, and the second `remove_dir_all` removed the first's new
//   session;
// - a controller runs whose session.json names the other one (or nothing),
//   so `cuenv down` cannot reach it;
// - `cuenv down` sends SIGINT to the unrelated process that now holds a dead
//   controller's PID, and `cuenv up` refuses to start because that PID is
//   "alive".
//
// Model checking of a finite instance, not a proof for all sizes.
module service_session {

  pure val LOCKING = "flock"

  pure val UPS = Set(1, 2)
  pure val STRANGER = 3
  pure val PROCS = Set(1, 2, 3)

  type Up = {
    pc: str,    // idle | probed_fresh | probed_stale | removed | made | running
                // | refused | stopped | crashed | locked
  }

  var ups: int -> Up
  var json: int            // 0: no session.json; else the PID written in it
  var dirExists: bool
  var lockHolder: int      // 0: lock free (flock mode)
  var pidMap: int -> int   // PID -> the process that holds that PID now
  var strangerSignalled: bool
  var refusedForStranger: bool   // `up` refused because a stranger holds the recorded PID
  var downPc: str          // idle | done

  action init = all {
    ups' = UPS.mapBy(_ => { pc: "idle" }),
    json' = 0, dirExists' = false, lockHolder' = 0,
    pidMap' = PROCS.mapBy(p => p),
    strangerSignalled' = false, refusedForStranger' = false, downPc' = "idle",
  }

  // kill(pid, 0): alive means some process holds that PID.
  pure def pidAlive(pm: int -> int, ups: int -> Up, pid: int): bool =
    val occupant = pm.get(pid)
    occupant == STRANGER or (ups.get(occupant).pc != "crashed" and ups.get(occupant).pc != "stopped"
                             and ups.get(occupant).pc != "refused")

  // Everything an `up` step leaves alone.
  action keep = all { lockHolder' = lockHolder, pidMap' = pidMap, strangerSignalled' = strangerSignalled,
                      refusedForStranger' = refusedForStranger, downPc' = downPc }

  action up_step(i: int): bool = {
    val u = ups.get(i)
    any {
      // ---- flock: lock first, then the stale cleanup and the write are safe.
      all { LOCKING == "flock", u.pc == "idle",
        if (lockHolder == 0) all {
          lockHolder' = i, ups' = ups.set(i, { pc: "locked" }),
          json' = json, dirExists' = dirExists, pidMap' = pidMap,
          strangerSignalled' = strangerSignalled, refusedForStranger' = refusedForStranger, downPc' = downPc,
        } else all {
          lockHolder' = lockHolder, ups' = ups.set(i, { pc: "refused" }),
          json' = json, dirExists' = dirExists, pidMap' = pidMap,
          strangerSignalled' = strangerSignalled, refusedForStranger' = refusedForStranger, downPc' = downPc,
        } },
      all { LOCKING == "flock", u.pc == "locked",
        // create_dir_all, then session.json for this PID (stale leftovers replaced).
        json' = i, dirExists' = true, ups' = ups.set(i, { pc: "running" }),
        keep },

      // ---- pid: probe, maybe remove, create, write.
      all { LOCKING == "pid", u.pc == "idle",
        val alive = json != 0 and pidAlive(pidMap, ups, json)
        all {
          ups' = ups.set(i, { pc: if (json == 0) "probed_fresh" else if (alive) "refused" else "probed_stale" }),
          refusedForStranger' = (refusedForStranger or (alive and pidMap.get(json) == STRANGER)),
          json' = json, dirExists' = dirExists, lockHolder' = lockHolder, pidMap' = pidMap,
          strangerSignalled' = strangerSignalled, downPc' = downPc,
        } },
      all { LOCKING == "pid", u.pc == "probed_stale",
        json' = 0, dirExists' = false, ups' = ups.set(i, { pc: "removed" }), keep },
      all { LOCKING == "pid", u.pc == "probed_fresh" or u.pc == "removed",
        dirExists' = true, ups' = ups.set(i, { pc: "made" }), json' = json, keep },
      all { LOCKING == "pid", u.pc == "made",
        json' = i, dirExists' = true, ups' = ups.set(i, { pc: "running" }), keep },

      // ---- either: the controller exits on SIGINT (see `down`) or crashes.
      all { u.pc == "running",
        // crash: nothing is cleaned up; the lock goes with the process.
        ups' = ups.set(i, { pc: "crashed" }),
        lockHolder' = if (lockHolder == i) 0 else lockHolder,
        json' = json, dirExists' = dirExists, pidMap' = pidMap,
        strangerSignalled' = strangerSignalled, refusedForStranger' = refusedForStranger, downPc' = downPc },
    }
  }

  // The operating system gives a dead controller's PID to the stranger.
  action reuse(i: int): bool = all {
    ups.get(i).pc == "crashed" or ups.get(i).pc == "stopped",
    pidMap.get(i) == i,
    pidMap' = pidMap.set(i, STRANGER),
    ups' = ups, json' = json, dirExists' = dirExists, lockHolder' = lockHolder,
    strangerSignalled' = strangerSignalled, refusedForStranger' = refusedForStranger, downPc' = downPc,
  }

  // `cuenv down`: SessionManager::request_shutdown.
  action down_step: bool = all {
    downPc == "idle",
    json != 0,
    val target = if (LOCKING == "flock") lockHolder else json
    // flock: the holder of the lock is the live controller, or nobody.
    // pid: whatever process has the recorded PID, if any.
    val occupant = if (LOCKING == "flock") lockHolder else pidMap.get(json)
    val alive = if (LOCKING == "flock") lockHolder != 0 else pidAlive(pidMap, ups, json)
    all {
      downPc' = "done",
      strangerSignalled' = (strangerSignalled or (alive and occupant == STRANGER)),
      // SIGINT: the controller shuts down gracefully and cleans up its session.
      ups' = if (alive and occupant != STRANGER) ups.set(occupant, { pc: "stopped" }) else ups,
      json' = if (alive and occupant != STRANGER) 0 else json,
      dirExists' = if (alive and occupant != STRANGER) false else dirExists,
      lockHolder' = if (alive and occupant != STRANGER and lockHolder == occupant) 0 else lockHolder,
      pidMap' = pidMap, refusedForStranger' = refusedForStranger,
    }
  }

  action quiescent = all {
    UPS.forall(i => ups.get(i).pc != "idle" and ups.get(i).pc != "probed_fresh"
                    and ups.get(i).pc != "probed_stale" and ups.get(i).pc != "removed"
                    and ups.get(i).pc != "made" and ups.get(i).pc != "locked"),
    ups' = ups, json' = json, dirExists' = dirExists, lockHolder' = lockHolder, pidMap' = pidMap,
    strangerSignalled' = strangerSignalled, refusedForStranger' = refusedForStranger, downPc' = downPc,
  }

  action step = any {
    nondet i = UPS.oneOf()
    up_step(i),
    nondet i = UPS.oneOf()
    reuse(i),
    down_step,
    quiescent,
  }

  // ---- properties ----------------------------------------------------------

  pure def running(us: int -> Up): Set[int] = UPS.filter(i => us.get(i).pc == "running")

  // At most one controller serves the project.
  val oneController = running(ups).size() <= 1

  // A running controller is the one `session.json` names, so `down`, `ps`
  // and `restart` reach it.
  val sessionNamesController = running(ups).forall(i => json == i)

  // `down` never signals a process that is not a controller.
  val neverSignalsStranger = not(strangerSignalled)

  // A dead controller never blocks `up`: a refusal is only for a live one.
  val noRefusalForStranger = not(refusedForStranger)

  val safety = and { oneController, sessionNamesController, neverSignalsStranger, noRefusalForStranger }

  // ---- witnesses (each expected to be VIOLATED) ----------------------------

  // Non-vacuity: a controller runs, and `down` stops one.
  val neverRuns = running(ups) == Set()
  val neverStopped = UPS.forall(i => ups.get(i).pc != "stopped")
  // A second `up` is refused while the first runs.
  val neverRefused = UPS.forall(i => ups.get(i).pc != "refused")
}
