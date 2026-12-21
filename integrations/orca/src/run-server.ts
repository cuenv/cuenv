// The socket that `cuenv task --events-socket` reports to. Each run is one connection.
import { randomUUID } from 'node:crypto'
import { mkdtempSync, rmSync } from 'node:fs'
import { createServer, type Server, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'

/** The events the plugin uses; cuenv sends others, and may add more. */
export type RunEvent =
  | { event: 'run_started'; runId: string }
  | { event: 'task_started' | 'task_finished' | 'task_skipped'; task: string }
  | { event: 'run_finished'; status: 'succeeded' | 'failed' | 'interrupted' }
  /** Not from cuenv: the connection ended. After anything but `run_finished`, cuenv was killed. */
  | { event: 'disconnected' }

export class RunServer {
  readonly #server: Server
  readonly #connections = new Set<Socket>()
  /** Only the user can open it, so nobody else can reach the socket in it. */
  readonly #directory: string | null
  /** The path to give cuenv, once it can connect. */
  readonly address: Promise<string>

  constructor(receive: (runId: string, event: RunEvent) => void) {
    const windows = process.platform === 'win32'
    this.#directory = windows ? null : mkdtempSync(join(tmpdir(), 'orca-cuenv-'))
    // cuenv takes forward slashes in a pipe's name, and no shell gives them a meaning.
    const address = this.#directory
      ? join(this.#directory, 'events.sock')
      : `//./pipe/orca-cuenv-${randomUUID()}`
    this.#server = createServer((connection) => this.#follow(connection, receive))
    this.address = new Promise((resolve, reject) => {
      this.#server.once('error', reject)
      this.#server.listen(windows ? address.replaceAll('/', '\\') : address, () => resolve(address))
    })
    // Whoever starts a run sees the error; until then it is not an unhandled one.
    this.address.catch(() => {})
  }

  dispose(): void {
    this.#server.close()
    for (const connection of this.#connections) {
      connection.destroy()
    }
    if (this.#directory) {
      rmSync(this.#directory, { recursive: true, force: true })
    }
  }

  #follow(connection: Socket, receive: (runId: string, event: RunEvent) => void): void {
    this.#connections.add(connection)
    let runId: string | null = null
    connection.on('error', () => connection.destroy())
    const lines = createInterface({ input: connection })
    lines.on('line', (line) => {
      const event = parseEvent(line)
      if (event?.event === 'run_started') {
        runId = event.runId
      }
      if (event && runId !== null) {
        receive(runId, event)
      }
    })
    lines.on('close', () => {
      this.#connections.delete(connection)
      if (runId !== null) {
        receive(runId, { event: 'disconnected' })
      }
    })
  }
}

function parseEvent(line: string): RunEvent | null {
  try {
    return JSON.parse(line) as RunEvent
  } catch {
    // A line cut short by the end of cuenv.
    return null
  }
}
