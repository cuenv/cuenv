// The plugin's worker: connects the focused workspace's tasks and their runs to Orca's events,
// panel requests and status bar.
import type { OrcaWorkerApi } from 'orca/worker'
import { errorMessage } from './host'
import type { Snapshot } from './protocol'
import { Runs } from './runs'
import { statusBarItem } from './status-bar'
import { FocusedTasks } from './tasks'

let dispose = () => {}

export default function activate(orca: OrcaWorkerApi): void {
  const tasks = new FocusedTasks(orca, publish)
  const runs = new Runs(orca, publish)
  dispose = () => {
    tasks.dispose()
    runs.dispose()
  }

  function snapshot(): Snapshot {
    const { workspace, listing } = tasks
    return { workspace, listing, runs: workspace ? runs.of(workspace.id) : [] }
  }

  function publish(): void {
    orca.panels.post('snapshot.changed', {})
    orca.host
      .call('statusBar.update', statusBarItem(snapshot()))
      .catch((cause: unknown) => orca.log(`The status bar is stale: ${errorMessage(cause)}`))
  }

  // Arrives once at the start, and also when a terminal opens, closes or is renamed.
  orca.events.on('workspace.changed', async ({ context }) => {
    const id = context?.workspaceId
    if (!context || !id) {
      await tasks.focus(null)
      return
    }
    runs.terminalsChanged(id, new Set(context.terminals.map((terminal) => terminal.id)))
    await tasks.focus({ id, name: context.displayName })
  })
  orca.settings.onDidChange(async ({ key }) => {
    if (key === 'cuenvPath') {
      await tasks.refresh()
    }
  })

  orca.panels.handle('snapshot.get', snapshot)
  orca.panels.handle('tasks.refresh', async () => {
    await tasks.refresh()
    return null
  })
  orca.panels.handle('task.run', async ({ workspaceId, name }) => {
    const { workspace, listing } = tasks
    const listed = workspace?.id === workspaceId && listing.status === 'ready' ? listing.tasks : []
    const task = listed.find((candidate) => candidate.name === name)
    if (!task) {
      throw new Error(`"${name}" is no longer a task of the focused workspace.`)
    }
    await runs.start(workspaceId, task)
    return null
  })
  orca.panels.handle('run.show', async ({ terminalId }) => {
    await runs.show(terminalId)
    return null
  })
  orca.commands.register('refresh', async () => {
    await tasks.refresh()
    return statusBarItem(snapshot()).tooltip
  })
}

export function deactivate(): void {
  dispose()
}
