// What the status bar item says about a snapshot.
import type { Snapshot } from './protocol'

const count = (total: number, noun: string) => `${total} ${noun}${total === 1 ? '' : 's'}`

export function statusBarItem({ workspace, listing, runs }: Snapshot) {
  const name = workspace?.name ?? ''
  const running = runs.filter(({ state }) => state === 'running').length
  const failed = runs.filter(({ state }) => state === 'failed' || state === 'killed').length
  const item = (text: string, tone: 'neutral' | 'accent' | 'danger', tooltip: string) => ({
    id: 'project',
    text,
    tone,
    tooltip: tooltip.slice(0, 256),
    visible: workspace !== null && listing.status !== 'remote' && listing.status !== 'no-project'
  })
  if (listing.status === 'error') {
    return item('cuenv', 'danger', `cuenv could not list the tasks of ${name}`)
  }
  if (running > 0) {
    return item(`cuenv: ${running} running`, 'accent', `${count(running, 'task')} running in ${name}`)
  }
  if (failed > 0) {
    return item(`cuenv: ${failed} failed`, 'danger', `${count(failed, 'task')} failed in ${name}`)
  }
  if (listing.status === 'ready') {
    return item(`cuenv: ${count(listing.total, 'task')}`, 'neutral', `cuenv tasks of ${name}`)
  }
  return item('cuenv', 'neutral', `Reading the cuenv tasks of ${name}`)
}
