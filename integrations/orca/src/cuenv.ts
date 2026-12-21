// Everything that knows about the cuenv CLI: listing tasks and spelling the command to run one.
import { execFile, type ExecFileException } from 'node:child_process'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { stripVTControlCharacters } from 'node:util'
import type { Listing, Task } from './protocol'

/** Keeps a snapshot under Orca's 1 MiB and 10,000 object limits. */
const MAX_TASKS = 2000
const MAX_DESCRIPTION = 200
const MAX_ERROR = 2000
const TIMEOUT_MS = 60_000

type JsonObject = Record<string, unknown>
type Finished = { error: ExecFileException | null; stdout: string; stderr: string }
type Invocation = { executable: string; directory: string; signal: AbortSignal }

function isObject(value: unknown): value is JsonObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function run(args: string[], { executable, directory, signal }: Invocation): Promise<Finished> {
  const options = {
    cwd: directory,
    signal,
    timeout: TIMEOUT_MS,
    maxBuffer: 64 * 1024 * 1024,
    env: { ...process.env, NO_COLOR: '1' }
  }
  return new Promise((resolve) => {
    execFile(executable, args, options, (error, stdout, stderr) =>
      resolve({ error, stdout, stderr })
    )
  })
}

export async function listTasks(invocation: Invocation): Promise<Listing> {
  const finished = await run(['task', '--output', 'json'], invocation)
  if (finished.error) {
    return failure(finished, invocation)
  }
  try {
    const tasks = parseTasks(finished.stdout)
    return { status: 'ready', tasks: tasks.slice(0, MAX_TASKS), total: tasks.length }
  } catch (cause) {
    return { status: 'error', message: `Could not read cuenv's task list: ${cause}` }
  }
}

/** Whether `cuenv task` has `--events-socket`, which cuenv 0.94 and older lack. */
export async function reportsEvents(invocation: Invocation): Promise<boolean> {
  const { stdout } = await run(['task', '--help'], invocation)
  return stdout.includes('--events-socket')
}

/** Reads the output of `cuenv task --output json`. */
export function parseTasks(output: string): Task[] {
  const listed: unknown = JSON.parse(output)
  if (!Array.isArray(listed)) {
    throw new Error('it is not a list')
  }
  return listed.map(parseTask)
}

function parseTask(entry: unknown): Task {
  if (!isObject(entry) || typeof entry.name !== 'string') {
    throw new Error('a task has no name')
  }
  const node = isObject(entry.node) ? entry.node : {}
  const group = entry.is_group === true
  const description = typeof node.description === 'string' ? node.description : null
  return {
    name: entry.name,
    description: description && description.slice(0, MAX_DESCRIPTION),
    group,
    // A group's other keys are its children, so one named `params` is a task.
    needsArguments: !group && needsArguments(node.params)
  }
}

/** `positional` is a list of parameters; every other key is one named parameter. */
function needsArguments(params: unknown): boolean {
  if (!isObject(params)) {
    return false
  }
  return Object.values(params)
    .flat()
    .some((param) => isObject(param) && param.required === true)
}

/** The error in cuenv's JSON envelope; null from cuenv 0.94 and older, which print none. */
function parseError(output: string): { code: unknown; message: string } | null {
  try {
    const envelope: unknown = JSON.parse(output)
    const error = isObject(envelope) ? envelope.error : null
    return isObject(error) && typeof error.message === 'string'
      ? { code: error.code, message: error.message }
      : null
  } catch {
    return null
  }
}

function failure({ error, stdout, stderr }: Finished, invocation: Invocation): Listing {
  const { executable, directory } = invocation
  if (error?.code === 'ENOENT') {
    // Node reports a missing working directory as a missing executable.
    const message = existsSync(directory)
      ? `Could not find "${executable}". Install cuenv, or set its path in this plugin's settings.`
      : `The workspace folder ${directory} does not exist.`
    return { status: 'error', message }
  }
  if (error?.killed) {
    return { status: 'error', message: 'cuenv took too long to list the tasks.' }
  }
  const reported = parseError(stdout)
  if (reported ? reported.code === 'no_project' : !existsSync(join(directory, 'env.cue'))) {
    return { status: 'no-project' }
  }
  const message = reported?.message ?? stripVTControlCharacters(stderr).trim()
  return { status: 'error', message: (message || String(error)).slice(0, MAX_ERROR) }
}

/** One word of a command line, for whichever shell the terminal runs. */
function shellWord(word: string): string {
  if (/^[\w./:][\w./:-]*$/.test(word)) {
    return word
  }
  // Single quotes are literal in POSIX shells, fish, nushell and PowerShell, but each escapes a
  // quote inside them differently, so such a word is refused rather than guessed at.
  if (/^[^-'\\\p{Cc}][^'\\\p{Cc}]*$/u.test(word)) {
    return `'${word}'`
  }
  throw new Error(`"${word}" cannot be quoted safely. Run the task from a terminal.`)
}

/** The command line that runs a task, and that sends its events when `events` says where. */
export function taskCommand(options: {
  executable: string
  task: string
  events: { socket: string; runId: string } | null
}): string {
  // A quoted first word is a string, not a command, in nushell and PowerShell.
  if (shellWord(options.executable) !== options.executable) {
    throw new Error(`The path "${options.executable}" needs quoting, which some shells refuse.`)
  }
  const events = options.events
    ? ['--events-socket', shellWord(options.events.socket), '--run-id', options.events.runId]
    : []
  return [options.executable, 'task', ...events, shellWord(options.task)].join(' ')
}
