// Follows the focused workspace and keeps the listing of its cuenv tasks current.
import { type FSWatcher, watch } from 'node:fs'
import type { OrcaWorkerApi } from 'orca/worker'
import { listTasks } from './cuenv'
import { errorMessage, executable } from './host'
import type { Listing, Workspace } from './protocol'

/** WSL folders are reachable from Windows by these paths, but their tools are not. */
const WSL_PATH = /^[\\/]{2}wsl(\.localhost|\$)[\\/]/i
/** Editors save in several steps. */
const SETTLE_MS = 200

export class FocusedTasks {
  workspace: Workspace | null = null
  listing: Listing = { status: 'loading' }
  readonly #orca: OrcaWorkerApi
  readonly #changed: () => void
  #latest = new AbortController()
  #watched: { directory: string; watcher: FSWatcher } | null = null
  #settling: NodeJS.Timeout | undefined

  constructor(orca: OrcaWorkerApi, changed: () => void) {
    this.#orca = orca
    this.#changed = changed
  }

  /** Shows another workspace. The one already shown is not listed again. */
  async focus(workspace: Workspace | null): Promise<void> {
    if (workspace?.id === this.workspace?.id) {
      return
    }
    this.workspace = workspace
    this.listing = { status: 'loading' }
    this.#unwatch()
    this.#changed()
    await this.refresh()
  }

  /** Lists the tasks again. A newer call supersedes one still running. */
  async refresh(): Promise<void> {
    this.#latest.abort()
    const { signal } = (this.#latest = new AbortController())
    if (!this.workspace) {
      return
    }
    const listing = await this.#list(this.workspace, signal).catch(
      (cause: unknown): Listing => ({ status: 'error', message: errorMessage(cause) })
    )
    if (!signal.aborted) {
      this.listing = listing
      this.#changed()
    }
  }

  dispose(): void {
    this.#latest.abort()
    this.#unwatch()
  }

  async #list(workspace: Workspace, signal: AbortSignal): Promise<Listing> {
    const { workspaces } = await this.#orca.host.call('workspace.list', {})
    const row = workspaces.find(({ id }) => id === workspace.id)
    if (!row) {
      throw new Error('Orca did not list this workspace.')
    }
    if ((row.hostId ?? 'local') !== 'local' || WSL_PATH.test(row.path)) {
      return { status: 'remote' }
    }
    const command = await executable(this.#orca)
    if (!signal.aborted) {
      this.#watch(row.path)
    }
    return listTasks({ executable: command, directory: row.path, signal })
  }

  /** Lists again when a CUE file directly in the workspace's folder changes. */
  #watch(directory: string): void {
    if (this.#watched?.directory === directory) {
      return
    }
    this.#unwatch()
    try {
      const watcher = watch(directory, (_event, file) => {
        if (file?.endsWith('.cue')) {
          clearTimeout(this.#settling)
          this.#settling = setTimeout(() => void this.refresh(), SETTLE_MS)
        }
      })
      watcher.on('error', () => this.#unwatch())
      this.#watched = { directory, watcher }
    } catch (cause) {
      this.#orca.log(`Changes to ${directory} are not followed: ${errorMessage(cause)}`)
    }
  }

  #unwatch(): void {
    clearTimeout(this.#settling)
    this.#watched?.watcher.close()
    this.#watched = null
  }
}
