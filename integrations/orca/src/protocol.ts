// The panel <-> worker contract, declared once: src/panel.tsx and src/worker.ts both read it.

export type Task = {
  /** The name `cuenv task` takes, such as `checks.clippy`. */
  name: string
  description: string | null
  group: boolean
  /** Has a required parameter, so it cannot start without arguments. */
  needsArguments: boolean
}

export type Workspace = { id: string; name: string }

export type Listing =
  | { status: 'loading' }
  /** On an SSH, WSL or paired machine, where the worker cannot run cuenv. */
  | { status: 'remote' }
  | { status: 'no-project' }
  | { status: 'error'; message: string }
  /** `total` is larger than `tasks` when there are too many to send. */
  | { status: 'ready'; tasks: Task[]; total: number }

export type RunState =
  /** Typed into a terminal, for the person to add arguments. */
  | 'waiting'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'interrupted'
  /** cuenv ended without a result, for example by `kill -9`. */
  | 'killed'
  /** Its terminal closed before it finished. */
  | 'closed'
  /** Started by a cuenv too old to say how it is going. */
  | 'started'

export type Run = {
  terminalId: string
  workspaceId: string
  task: string
  state: RunState
  /** Milliseconds since the epoch of the last change of `state`. */
  since: number
  /** The tasks of its graph that run now. */
  active: string[]
  /** How many tasks of its graph are done. */
  finished: number
}

/** Everything the panel shows. */
export type Snapshot = {
  /** The focused workspace. */
  workspace: Workspace | null
  listing: Listing
  /** The latest run of each task of the focused workspace, newest first. */
  runs: Run[]
}

declare module 'orca' {
  interface PluginRequests {
    'snapshot.get': { output: Snapshot }
    'tasks.refresh': { output: null }
    'task.run': { input: { workspaceId: string; name: string }; output: null }
    'run.show': { input: { terminalId: string }; output: null }
  }
  interface PluginPanelEvents {
    /** Ask for `snapshot.get` again; it may be larger than a post can be. */
    'snapshot.changed': Record<string, never>
  }
}
