// Starts tasks in Orca terminals and follows them through `cuenv task --events-socket`.
import type { OrcaWorkerApi } from 'orca/worker'
import { taskCommand } from './cuenv'
import { errorMessage, executable } from './host'
import type { Run, RunState, Task } from './protocol'
import { type RunEvent, RunServer } from './run-server'

/** A graph can start many tasks at once, and Orca limits how often a plugin may post. */
const PROGRESS_INTERVAL_MS = 150

const UNFINISHED: ReadonlySet<RunState> = new Set<RunState>(['waiting', 'running', 'killed'])

type TrackedRun = Pick<Run, 'id' | 'task' | 'state' | 'since'> & {
  workspaceId: string
  /** Null until Orca has opened it. */
  terminalId: string | null
  /** Orca has listed the terminal, so its absence means that it closed. */
  listed: boolean
  /** The tasks of the graph that run now, and those that are done. */
  active: Set<string>
  done: Set<string>
}

export class Runs {
  readonly #orca: OrcaWorkerApi
  readonly #changed: () => void
  readonly #server = new RunServer({
    event: (id, event) => this.#receive(id, event),
    ended: (id) => this.#ended(id)
  })
  /** Newest first, one per task and workspace. */
  #runs: TrackedRun[] = []
  #count = 0
  #progress: NodeJS.Timeout | null = null

  constructor(orca: OrcaWorkerApi, changed: () => void) {
    this.#orca = orca
    this.#changed = changed
  }

  of(workspaceId: string): Run[] {
    return this.#runs
      .filter((run) => run.workspaceId === workspaceId)
      .map(({ id, task, state, since, active, done }) => ({
        id,
        task,
        state,
        since,
        active: [...active],
        done: done.size
      }))
  }

  async start(workspaceId: string, task: Task): Promise<void> {
    const id = String(++this.#count)
    const command = taskCommand({
      executable: await executable(this.#orca),
      task: task.name,
      socket: await this.#server.address,
      runId: id
    })
    const run: TrackedRun = {
      id,
      task: task.name,
      state: 'waiting',
      since: Date.now(),
      workspaceId,
      terminalId: null,
      listed: false,
      active: new Set(),
      done: new Set()
    }
    // Before the terminal opens: a short task can finish before Orca answers.
    this.#runs = [
      run,
      ...this.#runs.filter((old) => old.task !== run.task || old.workspaceId !== workspaceId)
    ]
    this.#changed()
    try {
      await this.#open(run, { command, typeOnly: task.needsArguments })
    } catch (cause) {
      this.#runs = this.#runs.filter((other) => other !== run)
      this.#changed()
      throw cause
    }
    // A command that waits for arguments is always shown, as nothing happens until it is completed.
    if (task.needsArguments || (await this.#orca.settings.get('focusTerminal')) !== false) {
      // The task runs either way.
      await this.show(id).catch((cause: unknown) => this.#orca.log(errorMessage(cause)))
    }
  }

  /** Focuses the terminal of a run. */
  async show(id: string): Promise<void> {
    const terminalId = this.#find(id)?.terminalId
    if (!terminalId) {
      throw new Error('This run has no terminal.')
    }
    await this.#orca.host.call('terminal.focus', { terminalId })
  }

  /** Notes which terminals a workspace has now, to end the runs whose terminal closed. */
  terminalsChanged(workspaceId: string, terminalIds: ReadonlySet<string>): void {
    for (const run of this.#runs.filter((run) => run.workspaceId === workspaceId)) {
      if (run.terminalId !== null && terminalIds.has(run.terminalId)) {
        run.listed = true
      } else if (run.listed && UNFINISHED.has(run.state)) {
        this.#enter(run, 'closed')
      }
    }
  }

  dispose(): void {
    this.#server.dispose()
    if (this.#progress) {
      clearTimeout(this.#progress)
    }
  }

  async #open(run: TrackedRun, options: { command: string; typeOnly: boolean }): Promise<void> {
    const { command, typeOnly } = options
    const { terminalId } = await this.#orca.host.call('terminal.create', {
      workspaceId: run.workspaceId,
      title: `cuenv ${run.task}`.slice(0, 80),
      ...(typeOnly ? {} : { command })
    })
    run.terminalId = terminalId
    if (typeOnly) {
      const text = `${command} `
      await this.#orca.host.call('terminal.sendText', { terminalId, text, enter: false })
    }
  }

  #find(id: string): TrackedRun | undefined {
    return this.#runs.find((run) => run.id === id)
  }

  #receive(id: string, event: RunEvent): void {
    const run = this.#find(id)
    if (!run) {
      return
    }
    switch (event.event) {
      case 'run_started':
        // Also when someone runs the command again from the terminal's history.
        run.done.clear()
        this.#enter(run, 'running')
        break
      case 'task_started':
        // Again for each attempt of a task that is retried.
        run.done.delete(event.task)
        run.active.add(event.task)
        this.#progressed()
        break
      case 'task_finished':
      case 'task_skipped':
        run.active.delete(event.task)
        run.done.add(event.task)
        this.#progressed()
        break
      case 'run_finished':
        this.#enter(run, event.status)
        break
    }
  }

  /** The connection of a run closed. */
  #ended(id: string): void {
    const run = this.#find(id)
    if (run?.state === 'running') {
      this.#enter(run, 'killed')
    }
  }

  #enter(run: TrackedRun, state: RunState): void {
    run.state = state
    run.since = Date.now()
    run.active.clear()
    this.#changed()
  }

  #progressed(): void {
    this.#progress ??= setTimeout(() => {
      this.#progress = null
      this.#changed()
    }, PROGRESS_INTERVAL_MS)
  }
}
