import { assert, test } from 'orca/testing'
import type { Task } from './protocol'
import { filterTasks, taskTree } from './task-tree'

const task = (name: string, extra: Partial<Task> = {}): Task => ({
  name,
  description: null,
  group: false,
  needsArguments: false,
  ...extra
})
const tasks = [
  task('build', { description: 'Compile it' }),
  task('ci', { group: true }),
  task('ci.rust', { group: true }),
  task('ci.rust.lint'),
  // Not in a group: cuenv lists no task named `docs`.
  task('docs.serve')
]

test('nests tasks under their nearest listed group and shows run states', () => {
  const run = { terminalId: 't', workspaceId: 'w', task: 'ci.rust.lint', since: 0, active: [], finished: 0 }
  const tree = taskTree(tasks, [{ ...run, state: 'failed' }])
  assert.deepEqual(
    tree.map(({ label }) => label),
    ['build', 'ci', 'docs.serve']
  )
  const lint = tree[1]?.children?.[0]?.children?.[0]
  assert.deepEqual(lint, { key: 'ci.rust.lint', label: 'lint', icon: 'error' })
})

test('filters by every word and keeps the groups of a match', () => {
  const names = (filter: string) => filterTasks(tasks, filter).map(({ name }) => name)
  assert.deepEqual(names('LINT rust'), ['ci', 'ci.rust', 'ci.rust.lint'])
  assert.deepEqual(names('compile'), ['build'])
  assert.deepEqual(names('nothing'), [])
  assert.equal(names(' ').length, tasks.length)
})
