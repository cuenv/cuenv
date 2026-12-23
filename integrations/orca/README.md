# cuenv for Orca

An [Orca](https://orca.dev) plugin that shows the cuenv tasks of the focused workspace and runs them in Orca terminals. It is in development and not listed in any Orca catalog.

- **Panel**: the tasks as a tree, with a filter. Select a task to run it with the button, or press Enter on it. Its latest run shows whether it is running (and which tasks of its graph are), succeeded, failed, was interrupted or was killed, with buttons to show its terminal and to run it again.
- **Arguments**: a task with a required parameter is typed into a new terminal without being run, so you can add its arguments.
- **Status bar**: the number of tasks, or how many are running or failed. It turns red when the configuration does not evaluate, and is hidden without a cuenv project. Press it to refresh.
- **Command**: `cuenv: Refresh tasks`.

It needs Orca 1.4.259 or newer, and a cuenv newer than 0.94.0 for `cuenv task --events-socket`.

## Install from a clone

```sh
orca plugin dev load integrations/orca
```

Orca prints what the plugin may do and the `--approve` command that loads it. The plugin has full access: its worker runs outside Orca's sandbox, because it has to run `cuenv`.

## Behaviour to know about

- The worker runs `cuenv task --output json` in the workspace's root folder when you focus a workspace, when a `.cue` file directly in that folder changes, and when you refresh. Like any cuenv command, this can update generated files such as `scripts.gen.cue`. Refresh after changing CUE files in other folders.
- Whether a task needs arguments comes from the `needs_arguments` field of that listing, which cuenv releases after 0.94.0 report. With an older cuenv, every task is treated as runnable without arguments.
- Only `package cuenv` in the root folder is read, not nested projects.
- SSH, WSL and paired-machine workspaces are not supported: plugin workers run only on the desktop machine.
- Runs are forgotten when the worker restarts, such as when the plugin is updated. The tasks themselves keep running.

## Develop

There is no build step; Orca transpiles the sources when it loads them.

```sh
orca plugin types .       # typings for the editor and tsc, ignored by Git
orca plugin validate .
orca plugin test .
orca plugin check .       # renders the panel in each src/panel.check.ts scenario
bunx tsc -p .             # after `bun install` in the repository root
orca plugin dev watch .   # loads the folder into Orca and reloads it on save
```

| File                | Purpose                                                      |
| ------------------- | ------------------------------------------------------------ |
| `src/cuenv.ts`      | Runs and parses `cuenv task`, builds the command to run      |
| `src/tasks.ts`      | Follows the focused workspace and lists its tasks            |
| `src/runs.ts`       | Starts tasks in terminals and follows them                   |
| `src/run-server.ts` | The socket that `cuenv task --events-socket` reports to      |
| `src/status-bar.ts` | What the status bar item says                                |
| `src/worker.ts`     | Connects those to Orca's events, panel requests and commands |
| `src/task-tree.ts`  | Filters the tasks and arranges them as a tree                |
| `src/panel.tsx`     | The sidebar panel                                            |
| `src/protocol.ts`   | The messages between the panel and the worker                |

The tests need Orca's CLI, so CI does not run them.
