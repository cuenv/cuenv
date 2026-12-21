// Runs the worker over a mock host, with a stand-in cuenv executable.
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { connect } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, assert, beforeEach, mockHost, mountWorker, test } from 'orca/testing'
import type { Snapshot } from './protocol'
import * as main from './worker'

let directory = ''
let executable = ''

beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), 'orca-cuenv-test-'))
  executable = join(directory, 'cuenv')
})
afterEach(() => rmSync(directory, { recursive: true, force: true }))

/** A cuenv that prints `help` for `--help` and otherwise runs `listing`. */
function fakeCuenv(listing: string, help = '--events-socket'): void {
  const body = `if (process.argv.includes('--help')) console.log('${help}'); else { ${listing} }`
  writeFileSync(executable, `#!/usr/bin/env node\n${body}\n`)
  chmodSync(executable, 0o755)
}

const printing = (value: unknown) => `console.log(${JSON.stringify(JSON.stringify(value))})`
const failing = (code: string, message: string) =>
  `${printing({ status: 'error', error: { code, message } })}; process.exitCode = 2`
const listing = printing([
  { name: 'build', is_group: false, node: { description: 'Compile', params: null } },
  { name: 'greet', is_group: false, node: { params: { positional: [{ required: true }] } } }
])

const context = (terminals: string[] = []) => ({
  workspaceId: 'w1',
  branch: 'main',
  displayName: 'demo',
  terminals: terminals.map((id) => ({ id }))
})

async function mountOn(options: { hostId?: string; focusTerminal?: boolean } = {}) {
  const { hostId = 'local', focusTerminal = true } = options
  const row = { id: 'w1', kind: 'worktree', name: 'demo', path: directory, branch: 'main', hostId }
  const host = mockHost({
    settings: { cuenvPath: executable, focusTerminal },
    results: {
      'workspace.list': { truncated: false, workspaces: [row] },
      'statusBar.update': { ok: true },
      'terminal.create': { terminalId: 't1' },
      'terminal.sendText': { accepted: true },
      'terminal.focus': { focused: true }
    }
  })
  const worker = await mountWorker(main, { host })
  const snapshot = () => worker.request('snapshot.get')
  /** Waits for a change that arrives from the file system or the socket. */
  const until = async (met: (snapshot: Snapshot) => boolean) => {
    for (const deadline = Date.now() + 5000; !met(await snapshot()); ) {
      assert.ok(Date.now() < deadline, `timed out at ${JSON.stringify(await snapshot())}`)
      await new Promise((resolve) => setTimeout(resolve, 20))
    }
  }
  return { host, worker, snapshot, until }
}

const statusText = (host: { callsOf(method: string): unknown[] }) =>
  (host.callsOf('statusBar.update') as { text: string }[]).at(-1)?.text

test('lists the focused workspace once, and again when a CUE file changes', async () => {
  fakeCuenv(listing)
  const { host, worker, snapshot, until } = await mountOn()
  await worker.emit('workspace.changed', { context: context() })
  const { listing: listed } = await snapshot()
  assert.ok(listed.status === 'ready')
  assert.deepEqual(
    listed.tasks.map(({ name }) => name),
    ['build', 'greet']
  )
  assert.equal(statusText(host), 'cuenv: 2 tasks')

  await worker.emit('workspace.changed', { context: context(['t9']) })
  assert.equal(host.callsOf('workspace.list').length, 1)

  fakeCuenv(printing([]))
  writeFileSync(join(directory, 'env.cue'), 'package cuenv\n')
  await until(({ listing }) => listing.status === 'ready' && listing.total === 0)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

/** Stands in for the cuenv that a terminal command starts. */
function reportTo(command: string) {
  const [, socket = '', runId] = /--events-socket (\S+) --run-id (\S+)/.exec(command) ?? []
  const connection = connect(socket)
  const send = (event: object) => connection.write(`${JSON.stringify(event)}\n`)
  send({ event: 'run_started', runId })
  return { send, end: () => connection.end() }
}

test('follows a run and its tasks through the events socket', async () => {
  fakeCuenv(listing)
  const { host, worker, snapshot, until } = await mountOn({ focusTerminal: false })
  await worker.emit('workspace.changed', { context: context() })
  const run = async () => {
    await worker.request('task.run', { workspaceId: 'w1', name: 'build' })
    return reportTo((host.callsOf('terminal.create').at(-1) as { command: string }).command)
  }

  const failing = await run()
  assert.deepEqual(host.callsOf('terminal.focus'), [])
  assert.equal((await snapshot()).runs[0]?.state, 'running')
  assert.equal(statusText(host), 'cuenv: 1 running')
  failing.send({ event: 'task_started', task: 'deps' })
  failing.send({ event: 'task_finished', task: 'deps', success: true })
  failing.send({ event: 'from_a_later_version' })
  failing.send({ event: 'task_started', task: 'build' })
  await until(({ runs }) => runs[0]?.finished === 1 && runs[0].active.join() === 'build')
  failing.send({ event: 'run_finished', status: 'failed', exitCode: 3 })
  failing.end()
  await until(({ runs }) => runs[0]?.state === 'failed')
  assert.equal(statusText(host), 'cuenv: 1 failed')

  // Running it again replaces the earlier run, and a cuenv that vanishes was killed.
  const killed = await run()
  assert.deepEqual(
    (await snapshot()).runs.map(({ state }) => state),
    ['running']
  )
  killed.end()
  await until(({ runs }) => runs[0]?.state === 'killed')
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('only types a task that needs arguments, and notices its terminal closing', async () => {
  fakeCuenv(listing)
  const { host, worker, snapshot } = await mountOn({ focusTerminal: false })
  await worker.emit('workspace.changed', { context: context() })
  await worker.request('task.run', { workspaceId: 'w1', name: 'greet' })
  assert.equal((host.callsOf('terminal.create')[0] as { command?: string }).command, undefined)
  const [typed] = host.callsOf('terminal.sendText') as { text: string; enter: boolean }[]
  assert.match(typed?.text ?? '', /greet $/)
  assert.equal(typed?.enter, false)
  assert.deepEqual(host.callsOf('terminal.focus'), [{ terminalId: 't1' }])

  // Orca may announce other terminals before it lists the new one.
  await worker.emit('workspace.changed', { context: context() })
  assert.equal((await snapshot()).runs[0]?.state, 'waiting')
  await worker.emit('workspace.changed', { context: context(['t1']) })
  await worker.emit('workspace.changed', { context: context() })
  assert.equal((await snapshot()).runs[0]?.state, 'closed')
  await worker.deactivate()
})

test('runs tasks untracked with a cuenv that has no events socket', async () => {
  fakeCuenv(listing, 'Usage')
  const { host, worker, snapshot } = await mountOn()
  await worker.emit('workspace.changed', { context: context() })
  await worker.request('task.run', { workspaceId: 'w1', name: 'build' })
  const [created] = host.callsOf('terminal.create') as { command: string }[]
  assert.equal(created?.command, `${executable} task build`)
  assert.equal((await snapshot()).runs[0]?.state, 'started')
  await worker.deactivate()
})

test('refuses a task the workspace does not list', async () => {
  fakeCuenv(printing([]))
  const { host, worker } = await mountOn()
  await worker.emit('workspace.changed', { context: context() })
  await assert.rejects(worker.request('task.run', { workspaceId: 'w1', name: 'build' }))
  assert.deepEqual(host.callsOf('terminal.create'), [])
  await worker.deactivate()
})

test('tells a missing project, a broken one and a missing cuenv apart', async () => {
  const { worker, snapshot } = await mountOn()
  const refreshed = async () => {
    await worker.request('tasks.refresh')
    return (await snapshot()).listing
  }
  await worker.emit('workspace.changed', { context: context() })
  const missing = (await snapshot()).listing
  assert.match(missing.status === 'error' ? missing.message : '', /Could not find/)

  fakeCuenv(failing('no_project', 'No CUE module found'))
  assert.deepEqual(await refreshed(), { status: 'no-project' })
  fakeCuenv(failing('eval', 'env.cue:3:1: expected label'))
  assert.deepEqual(await refreshed(), { status: 'error', message: 'env.cue:3:1: expected label' })

  // cuenv 0.94 and older print the error for people only.
  fakeCuenv(`console.error('\\u001b[31mbroken\\u001b[0m'); process.exitCode = 2`)
  assert.deepEqual(await refreshed(), { status: 'no-project' })
  writeFileSync(join(directory, 'env.cue'), '')
  assert.deepEqual(await refreshed(), { status: 'error', message: 'broken' })
  await worker.deactivate()
})

test('does not run cuenv for a remote workspace, and hides the status bar item', async () => {
  const { host, worker, snapshot } = await mountOn({ hostId: 'ssh:box' })
  await worker.emit('workspace.changed', { context: context() })
  assert.deepEqual((await snapshot()).listing, { status: 'remote' })
  assert.equal((host.callsOf('statusBar.update').at(-1) as { visible: boolean }).visible, false)
  await worker.deactivate()
})
