// The sidebar panel: the focused workspace's cuenv tasks as a tree, and how their runs are going.
// No build step: Orca strips the types and compiles the JSX when the panel loads.
import {
  atom,
  Badge,
  Button,
  Callout,
  Card,
  Code,
  derived,
  EmptyState,
  Heading,
  IconButton,
  Input,
  List,
  ListItem,
  plugin,
  read,
  RelativeTime,
  Row,
  set,
  Skeleton,
  Stack,
  Text,
  Tree,
  type PanelContext,
  type Tone
} from 'orca'
import type { Listing, Run, RunState, Snapshot, Task } from './protocol'
import { filterTasks, RUN_ICONS, taskTree } from './task-tree'

const RUN_TONES: Record<RunState, Tone> = {
  waiting: 'warning',
  running: 'accent',
  succeeded: 'success',
  failed: 'danger',
  interrupted: 'warning',
  killed: 'danger',
  closed: 'neutral',
  started: 'neutral'
}

/** Null until the worker first answers. */
const snapshot = atom<Snapshot | null>(null)
const filter = atom('')
const selected = atom<string | null>(null)
const failure = atom<string | null>(null)

const tasks = derived<Task[]>(() => {
  const listing = read(snapshot)?.listing
  return listing?.status === 'ready' ? listing.tasks : []
})
const shownTasks = derived(() => filterTasks(read(tasks), read(filter)))
const selectedTask = derived(() => read(tasks).find(({ name }) => name === read(selected)))

async function attempt(action: () => Promise<unknown>): Promise<void> {
  set(failure, null)
  try {
    await action()
  } catch (cause) {
    set(failure, cause instanceof Error ? cause.message : String(cause))
  }
}

const load = () => attempt(async () => set(snapshot, await plugin.request('snapshot.get')))
const refresh = () => attempt(() => plugin.request('tasks.refresh', undefined, { timeoutMs: 90_000 }))
const show = (terminalId: string) => attempt(() => plugin.request('run.show', { terminalId }))
const start = (name: string) =>
  attempt(async () => {
    const workspace = read(snapshot)?.workspace
    if (workspace) {
      await plugin.request('task.run', { workspaceId: workspace.id, name })
    }
  })

/** Runs once before the first render; what it pushes to `subscriptions` ends with the panel. */
export function setup(ctx: PanelContext): void {
  ctx.subscriptions.push(plugin.on('snapshot.changed', load))
  void load()
}

/** What a run of several tasks is doing, or null when its state says it all. */
function progress({ task, active, finished }: Run): string | null {
  const others = active.filter((name) => name !== task)
  if (others.length === 0 && (active.length === 0 || finished === 0)) {
    return null
  }
  const names = active.slice(0, 3).join(', ')
  const more = active.length > 3 ? ` and ${active.length - 3} more` : ''
  return `${finished} done · ${names}${more}`
}

function RunItem({ run }: { run: Run }) {
  const doing = progress(run)
  return (
    <ListItem title={run.task} icon={RUN_ICONS[run.state]}>
      <Row gap="xs">
        <Badge tone={RUN_TONES[run.state]}>{run.state}</Badge>
        <Text muted size="xs">
          <RelativeTime at={run.since} />
        </Text>
        {run.state === 'closed' ? null : (
          <IconButton
            icon="terminal"
            label={`Show the terminal of ${run.task}`}
            size="sm"
            variant="ghost"
            onPress={() => show(run.terminalId)}
          />
        )}
        <IconButton
          icon="refresh"
          label={`Run ${run.task} again`}
          size="sm"
          variant="ghost"
          disabled={run.state === 'running'}
          onPress={() => start(run.task)}
        />
      </Row>
      {doing ? (
        <Text muted size="xs">
          {doing}
        </Text>
      ) : null}
    </ListItem>
  )
}

function SelectedTask({ task }: { task: Task }) {
  return (
    <Card title={task.name} {...(task.description ? { description: task.description } : {})}>
      <Button icon="play" size="sm" onPress={() => start(task.name)}>
        {task.needsArguments ? 'Add arguments…' : task.group ? 'Run group' : 'Run'}
      </Button>
    </Card>
  )
}

function Tasks({ total, runs }: { total: number; runs: Run[] }) {
  const task = read(selectedTask)
  const shown = read(shownTasks)
  // While filtering, groups are open so that every match shows; otherwise Orca keeps which are.
  const filtering = read(filter).trim() !== ''
  const expanded = filtering ? { expanded: shown.map(({ name }) => name) } : {}
  return (
    <Stack gap="md">
      {runs.length > 0 ? (
        <List label="Runs">
          {runs.map((run) => (
            <RunItem key={run.terminalId} run={run} />
          ))}
        </List>
      ) : null}
      <Input
        label="Filter tasks"
        labelHidden
        type="search"
        placeholder="Filter tasks"
        value={read(filter)}
        onChange={(value) => set(filter, value)}
      />
      {task ? <SelectedTask task={task} /> : null}
      {shown.length > 0 ? (
        <Tree
          key={filtering ? 'filtered' : 'all'}
          label="Tasks"
          items={taskTree(shown, runs)}
          {...(task ? { selected: task.name } : {})}
          {...expanded}
          onSelect={({ key }) => set(selected, key)}
          onAction={({ key }) => start(key)}
        />
      ) : (
        <Text muted>No task matches the filter.</Text>
      )}
      {total > read(tasks).length ? (
        <Text muted size="xs">
          Only the first {read(tasks).length} of {total} tasks are listed.
        </Text>
      ) : null}
    </Stack>
  )
}

function Body({ listing, runs }: { listing: Listing; runs: Run[] }) {
  switch (listing.status) {
    case 'loading':
      return <Skeleton lines={5} label="Reading tasks" />
    case 'remote':
      return (
        <EmptyState
          icon="cloud"
          title="Remote workspace"
          description="Tasks are listed only for workspaces on this machine."
        />
      )
    case 'no-project':
      return (
        <EmptyState
          icon="layers"
          title="No cuenv project"
          description="This workspace has no env.cue in its root folder."
        />
      )
    case 'error':
      return (
        <Callout tone="danger" title="cuenv could not list the tasks">
          <Code block>{listing.message}</Code>
        </Callout>
      )
    case 'ready':
      return listing.total > 0 ? (
        <Tasks total={listing.total} runs={runs} />
      ) : (
        <EmptyState icon="layers" title="No tasks" description="This project defines no tasks." />
      )
  }
}

export default function Panel() {
  const current = read(snapshot)
  const failed = read(failure)
  if (current && !current.workspace) {
    return (
      <EmptyState
        icon="folder"
        title="No workspace"
        description="Focus a workspace to see its tasks."
      />
    )
  }
  return (
    <Stack gap="md">
      <Row justify="between">
        <Heading>{current?.workspace?.name ?? 'cuenv'}</Heading>
        <IconButton
          icon="refresh"
          label="Refresh tasks"
          variant="ghost"
          size="sm"
          onPress={refresh}
        />
      </Row>
      {failed ? (
        <Callout tone="danger" title="That did not work">
          <Text>{failed}</Text>
          <Button size="sm" variant="ghost" onPress={() => set(failure, null)}>
            Dismiss
          </Button>
        </Callout>
      ) : null}
      <Body listing={current?.listing ?? { status: 'loading' }} runs={current?.runs ?? []} />
    </Stack>
  )
}
