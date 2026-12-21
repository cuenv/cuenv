import { assert, hostError, mockHost, mount, test } from 'orca/testing'
import * as panel from './panel'
import type { Snapshot } from './protocol'

const empty: Snapshot = { workspace: null, listing: { status: 'loading' }, runs: [] }
const ready: Snapshot = {
  workspace: { id: 'w1', name: 'demo' },
  listing: {
    status: 'ready',
    total: 4,
    tasks: [
      { name: 'build', description: 'Compile', group: false, needsArguments: false },
      { name: 'checks', description: null, group: true, needsArguments: false },
      { name: 'checks.lint', description: null, group: false, needsArguments: false },
      { name: 'greet', description: null, group: false, needsArguments: true }
    ]
  },
  runs: []
}

test('runs the selected task, and one activated in the tree', async () => {
  const runs: unknown[] = []
  const host = mockHost({
    requests: {
      'snapshot.get': ready,
      'task.run': (input) => {
        runs.push(input.name)
        return null
      }
    }
  })
  const view = await mount(panel, { host })
  const tree = { type: 'Tree' }

  await view.selectItem(tree, 'greet')
  assert.ok(view.find({ text: 'Add arguments…' }))
  await view.selectItem(tree, 'build')
  await view.press({ text: 'Run' })

  await view.type({ label: 'Filter tasks' }, 'lint')
  assert.deepEqual(view.expandedOf(tree), ['checks', 'checks.lint'])
  await view.activateItem(tree, 'checks.lint')
  assert.deepEqual(runs, ['build', 'checks.lint'])
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
})

test('follows the worker, shows runs and reports a failed request', async () => {
  let current = empty
  const host = mockHost({
    requests: {
      'snapshot.get': () => current,
      'run.show': () => {
        throw hostError('action_failed', 'no such terminal')
      }
    }
  })
  const view = await mount(panel, { host })
  assert.ok(view.find({ label: 'No workspace' }))

  current = {
    ...ready,
    runs: [
      {
        terminalId: 't1',
        workspaceId: 'w1',
        task: 'build',
        state: 'failed',
        since: 0,
        active: [],
        finished: 1
      }
    ]
  }
  await view.post('snapshot.changed', {})
  assert.ok(view.find({ text: 'failed' }))
  await view.press({ label: 'Show the terminal of build' })
  assert.ok(view.find({ text: /no such terminal/ }))
  await view.unmount()
})
