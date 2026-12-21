// Starts tasks in Orca terminals and follows them through `cuenv task --events-socket`.
import { homedir } from 'node:os'
import type { OrcaWorkerApi } from 'orca/worker'
import { reportsEvents, taskCommand } from './cuenv'
import { errorMessage, executable } from './host'
import type { Run, Task } from './protocol'
import { type RunEvent, RunServer } from './run-server'

/** A graph can start many tasks at once, and Orca limits how often a plugin may post. */
const PROGRESS_INTERVAL_MS = 150

type TrackedRun = Run & {
  /** What cuenv calls the run in its events. */
  id: string
  /** Orca has listed the terminal, so its absence means that it closed. */
  listed: boolean
}

export class Runs {
  readonly #orca: OrcaWorkerApi
  readonly #changed: () => void
  readonly #server = new RunServer((id, event) => this.#receive(id, event))
  /** Newest first, one per task and workspace. */
  #runs: TrackedRun[] = []
  /** Runs whose terminal Orca is still opening. A short task can finish before it is done. */
  readonly #opening = new Set<TrackedRun>()
  #count = 0
  #progress: NodeJS.Timeout | null = null

  constructor(orca: OrcaWorkerApi, changed: () => void) {
    this.#orca = orca
    this.#changed = changed
  }

  of(workspaceId: string): Run[] {
    return this.#runs
      .filter((run) => run.workspaceId === workspaceId)
      .map(({ id: _id, listed: _listed, ...run }) => run)
  }

  async start(workspaceId: string, task: Task): Promise<void> {
    const command = await executable(this.#orca)
    const id = String(++this.#count)
    const socket = await this.#socketFor(command)
    const line = taskCommand({
      executable: command,
      task: task.name,
      events: socket === null ? null : { socket, runId: id }
    })
    const run: TrackedRun = {
      id,
      terminalId: '',
      workspaceId,
      task: task.name,
      state: task.needsArguments ? 'waiting' : socket === null ? 'started' : 'running',
      since: Date.now(),
      active: [],
      finished: 0,
      listed: false
    }
    this.#opening.add(run)
    try {
      const { terminalId } = await this.#orca.host.call('terminal.create', {
        workspaceId,
        title: `cuenv ${task.name}`.slice(0, 80),
        ...(task.needsArguments ? {} : { command: line })
      })
      run.terminalId = terminalId
    } finally {
      this.#opening.delete(run)
    }
    this.#add(run)
    const { terminalId } = run
    if (task.needsArguments) {
      const text = `${line} `
      await this.#orca.host.call('terminal.sendText', { terminalId, text, enter: false })
    }
    // A command that waits for arguments is always shown, as nothing happens until it is completed.
    if (task.needsArguments || (await this.#orca.settings.get('focusTerminal')) !== false) {
      // The task runs either way.
      await this.show(terminalId).catch((cause: unknown) => this.#orca.log(errorMessage(cause)))
    }
  }

  async show(terminalId: string): Promise<void> {
    await this.#orca.host.call('terminal.focus', { terminalId })
  }

  /** Notes which terminals a workspace has now, to end the runs whose terminal closed. */
  terminalsChanged(workspaceId: string, terminalIds: ReadonlySet<string>): void {
    let closed = false
    for (const run of this.#runs.filter((run) => run.workspaceId === workspaceId)) {
      if (terminalIds.has(run.terminalId)) {
        run.listed = true
      } else if (run.listed && ['running', 'waiting', 'killed'].includes(run.state)) {
        closed = true
        enter(run, 'closed')
      }
    }
    if (closed) {
      this.#changed()
    }
  }

  dispose(): void {
    this.#server.dispose()
    if (this.#progress) {
      clearTimeout(this.#progress)
    }
  }

  /** Where cuenv reports the run, or null when it cannot. */
  async #socketFor(command: string): Promise<string | null> {
    const invocation = {
      executable: command,
      directory: homedir(),
      signal: AbortSignal.timeout(10_000)
    }
    try {
      return (await reportsEvents(invocation)) ? await this.#server.address : null
    } catch (cause) {
      this.#orca.log(`Runs are not followed: ${errorMessage(cause)}`)
      return null
    }
  }

  #add(run: TrackedRun): void {
    this.#runs = [
      run,
      ...this.#runs.filter(
        ({ task, workspaceId }) => task !== run.task || workspaceId !== run.workspaceId
      )
    ]
    this.#changed()
  }

  #receive(id: string, event: RunEvent): void {
    const run = [...this.#opening, ...this.#runs].find((run) => run.id === id)
    if (!run || run.state === 'closed') {
      return
    }
    switch (event.event) {
      case 'run_started':
        // Also when someone runs the command again from the terminal's history.
        run.finished = 0
        enter(run, 'running')
        break
      case 'task_started':
        run.active = [...run.active.filter((task) => task !== event.task), event.task]
        return this.#progressed()
      case 'task_finished':
      case 'task_skipped':
        run.active = run.active.filter((task) => task !== event.task)
        run.finished += 1
        return this.#progressed()
      case 'run_finished':
        enter(run, event.status)
        break
      case 'disconnected':
        if (run.state !== 'running') {
          return
        }
        enter(run, 'killed')
        break
      default:
        // An event that this version of the plugin does not know.
        return
    }
    this.#changed()
  }

  #progressed(): void {
    this.#progress ??= setTimeout(() => {
      this.#progress = null
      this.#changed()
    }, PROGRESS_INTERVAL_MS)
  }
}

function enter(run: TrackedRun, state: Run['state']): void {
  run.state = state
  run.since = Date.now()
  run.active = []
}
