// `orca plugin check` renders the panel once per scenario. The worker is stubbed so the result
// does not depend on a cuenv install.
import { defineCheck } from 'orca/testing'
import type { Listing, Run, RunState, Snapshot } from './protocol'

const answering = (snapshot: Snapshot) => ({ requests: { 'snapshot.get': snapshot } })
const showing = (listing: Listing, runs: Run[] = []) =>
  answering({ workspace: { id: 'w1', name: 'demo' }, listing, runs })

const ready: Listing = {
  status: 'ready',
  total: 3,
  tasks: [
    { name: 'checks', description: null, group: true, needsArguments: false },
    { name: 'checks.clippy', description: 'Lint', group: false, needsArguments: false },
    { name: 'greet', description: 'Say hello', group: false, needsArguments: true }
  ]
}
const states: RunState[] = [
  'waiting',
  'running',
  'succeeded',
  'failed',
  'interrupted',
  'killed',
  'closed',
  'started'
]

export default defineCheck({
  'no workspace': answering({ workspace: null, listing: { status: 'loading' }, runs: [] }),
  loading: showing({ status: 'loading' }),
  remote: showing({ status: 'remote' }),
  'no project': showing({ status: 'no-project' }),
  error: showing({ status: 'error', message: 'env.cue:3:1: expected label' }),
  'no tasks': showing({ status: 'ready', tasks: [], total: 0 }),
  tasks: showing(ready),
  'too many tasks': showing({ ...ready, total: 5000 }),
  'every run state': showing(
    ready,
    states.map((state) => ({
      terminalId: state,
      workspaceId: 'w1',
      task: `task-${state}`,
      state,
      since: 0,
      active: state === 'running' ? ['checks.clippy', 'checks.fmt'] : [],
      finished: 3
    }))
  )
})
