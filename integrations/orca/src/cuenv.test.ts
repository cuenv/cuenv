import { assert, test } from 'orca/testing'
import { parseTasks, taskCommand } from './cuenv'

test('reads groups, descriptions and whether cuenv says a task needs arguments', () => {
  const task = (name: string, node: object, is_group = false, needs_arguments = false) => ({
    name,
    node,
    is_group,
    needs_arguments
  })
  const parsed = parseTasks(
    JSON.stringify([
      task('checks', { type: 'group', params: { required: true } }, true, true),
      task('build', { description: 'Compile', params: null }),
      task('greet', { params: { positional: [{ required: true }] } }, false, true),
      // cuenv uses the default first, so this one runs without arguments.
      task('defaulted', { params: { env: { required: true, default: 'dev' } } })
    ])
  )
  assert.deepEqual(
    parsed.map(({ name, group, needsArguments }) => [name, group, needsArguments]),
    [
      ['checks', true, false],
      ['build', false, false],
      ['greet', false, true],
      ['defaulted', false, false]
    ]
  )
  assert.equal(parsed[1]?.description, 'Compile')
})

test('refuses output that is not a task list', () => {
  assert.throws(() => parseTasks('{}'), /not a list/)
  assert.throws(() => parseTasks('[{}]'), /no name/)
})

test('quotes only what needs it and refuses what no quoting covers', () => {
  const reporting = { executable: 'cuenv', socket: '/tmp/x.sock', runId: '1' }
  const command = (task: string) => taskCommand({ ...reporting, task })
  const prefix = 'cuenv task --events-socket /tmp/x.sock --run-id 1'
  assert.equal(command('checks.clippy'), `${prefix} checks.clippy`)
  assert.equal(command('a b; $(rm)'), `${prefix} 'a b; $(rm)'`)
  for (const name of ["it's", '--help', 'a\nb', 'a\\', '']) {
    assert.throws(() => command(name), /cannot be quoted safely/)
  }
  const spaced = { ...reporting, socket: '/tmp/a b/x.sock', task: 'build' }
  assert.match(taskCommand(spaced), /--events-socket '\/tmp\/a b\/x.sock' --run-id 1 build$/)
  assert.throws(() => taskCommand({ ...spaced, executable: '/my apps/cuenv' }), /needs quoting/)
})
