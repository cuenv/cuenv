// Arranges the flat list of tasks as the tree the panel draws.
import type { IconName, TreeItem } from 'orca'
import type { Run, RunState, Task } from './protocol'

export const RUN_ICONS: Record<RunState, IconName> = {
  waiting: 'edit',
  running: 'play',
  succeeded: 'check',
  failed: 'error',
  interrupted: 'stop',
  killed: 'error',
  closed: 'close',
  started: 'terminal'
}

type Branch = { item: TreeItem; children: Branch[] }

/** Tasks whose name or description holds every word, with the groups that lead to them. */
export function filterTasks(tasks: readonly Task[], filter: string): Task[] {
  const words = filter.toLowerCase().split(/\s+/).filter(Boolean)
  const matches = tasks.filter(({ name, description }) => {
    const text = `${name} ${description ?? ''}`.toLowerCase()
    return words.every((word) => text.includes(word))
  })
  const kept = new Set(matches.flatMap(({ name }) => [name, ...ancestors(name)]))
  return tasks.filter(({ name }) => kept.has(name))
}

/** `a` and `a.b` for `a.b.c`. */
function ancestors(name: string): string[] {
  const segments = name.split('.')
  return segments.slice(1).map((_, index) => segments.slice(0, index + 1).join('.'))
}

export function taskTree(tasks: readonly Task[], runs: readonly Run[]): TreeItem[] {
  const states = new Map(runs.map(({ task, state }) => [task, state]))
  const branches = new Map<string, Branch>()
  const roots: Branch[] = []
  // cuenv lists a group before its children.
  for (const task of tasks) {
    const parent = ancestors(task.name)
      .reverse()
      .map((name) => ({ name, branch: branches.get(name) }))
      .find(({ branch }) => branch)
    const state = states.get(task.name)
    const branch: Branch = {
      children: [],
      item: {
        key: task.name,
        label: parent ? task.name.slice(parent.name.length + 1) : task.name,
        // No description: it would cut the names short in a narrow sidebar.
        icon: state ? RUN_ICONS[state] : task.group ? 'layers' : 'terminal'
      }
    }
    branches.set(task.name, branch)
    ;(parent?.branch?.children ?? roots).push(branch)
  }
  return roots.map(draw)
}

function draw({ item, children }: Branch): TreeItem {
  return children.length > 0 ? { ...item, children: children.map(draw) } : item
}
