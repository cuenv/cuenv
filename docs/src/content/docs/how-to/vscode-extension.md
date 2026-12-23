---
title: VSCode Extension
description: Official VSCode integration for cuenv
---

The official cuenv VSCode extension adds IDE integration for managing environments, running tasks, and visualizing dependencies from your editor.

## Status

The extension lives in the repository at [`integrations/vscode`](https://github.com/cuenv/cuenv/tree/main/integrations/vscode). Each cuenv release publishes it to the VS Code Marketplace as `cuenv.cuenv-vscode`, at the release's version, from the `vscode.publish` task of the `release` pipeline in `env.cue`. No `.vsix` file is attached to the GitHub release.

The Marketplace listing is still at 0.15.7, from December 2025, because publishing stopped when the release workflow was regenerated in that month. It resumes with the first release after 0.94.0. Until then, install the extension from source.

The extension reads `cuenv task --output json`, `cuenv env list --output json` and `cuenv env print --output json`. Completion of task references offers the tasks of the current project only: cuenv has no workspace-wide task listing.

## Installation

### From the VS Code Marketplace

Once a release has published it, search for "Cuenv" in the Extensions panel, or:

```bash
code --install-extension cuenv.cuenv-vscode
```

### From source

Build and install it from a clone of the repository:

```bash
git clone https://github.com/cuenv/cuenv.git
cd cuenv

# Install dependencies, then test, bundle and package a local .vsix
bun install
cd integrations/vscode
bun run test
bun run bundle
bun run package

# Install the locally built extension
code --install-extension cuenv-vscode-0.0.0-dev.vsix
```

`cuenv task vscode.package` does the same from the repository root, at the workspace version, and writes `dist/vscode/cuenv-vscode-<version>.vsix`. Every pull request and the release dry run run it, so a broken extension build fails before a release.

## Requirements

- The `cuenv` binary must be installed and available in your PATH (or configured in settings)
- A project with an `env.cue` file in the workspace

## Features

### Activity Bar Explorer

The extension adds a **Cuenv** panel to the Activity Bar with three views:

- **Tasks**: Browse and run all defined tasks
- **Environments**: Switch between environments (development, production, etc.)
- **Variables**: View environment variables for the selected environment

### Task Explorer

View all tasks defined in your CUE configuration. Each task displays with:

- Task name and hierarchy (nested tasks shown with dot notation)
- Inline **Run** button to execute the task
- Dependencies and metadata from task definitions

Click the play button or use the context menu to run any task in the integrated terminal.

### Environment Switcher

Quickly switch between environments defined in your configuration:

1. Open the **Environments** view in the Cuenv panel
2. Click on an environment to activate it
3. All subsequent task runs will use that environment's variables

The currently selected environment affects:

- Task execution context
- Variables displayed in the Variables view
- Environment variables passed to the terminal

### Variables View

Inspect environment variables for the currently selected environment:

- Variables are grouped and displayed with their values
- Secret values are masked for security
- Use the **Copy Variable** command to copy non-secret values to clipboard

### Task Dependency Graph

Visualize task dependencies with an interactive Mermaid-based graph:

1. Click the **Show Dependency Graph** icon in the Tasks view title bar
2. A webview opens showing all tasks and their relationships
3. Arrows indicate dependency direction (`dependsOn` relationships)

This helps understand complex build pipelines and task orchestration.

### CodeLens Integration

When editing `env.cue` files, inline **Run** buttons appear above task definitions:

```cue
tasks: {
    build: {  // ▶ Run build (CodeLens button appears here)
        command: "cargo"
        args: ["build", "--release"]
    }
}
```

Click the CodeLens to run that specific task without navigating to the sidebar.

### Auto-Refresh

The extension automatically refreshes when CUE files change:

- Watches all `*.cue` files in the workspace
- Also watches parent `env.cue` files (for monorepo setups)
- Updates Tasks, Environments, and Variables views on file save

Use the **Refresh** button in the Tasks view title bar to manually refresh.

## Commands

| Command                        | Description                            |
| ------------------------------ | -------------------------------------- |
| `Cuenv: Refresh`               | Refresh all data from cuenv CLI        |
| `Cuenv: Run Task`              | Run a specific task                    |
| `Cuenv: Set Environment`       | Switch to a different environment      |
| `Cuenv: Show Dependency Graph` | Open the task dependency visualization |
| `Cuenv: Copy Variable`         | Copy a variable value to clipboard     |

Access commands via the Command Palette (`Cmd+Shift+P` / `Ctrl+Shift+P`).

## Configuration

Configure the extension in VS Code settings:

| Setting                | Default | Description                  |
| ---------------------- | ------- | ---------------------------- |
| `cuenv.executablePath` | `cuenv` | Path to the cuenv executable |

Example `settings.json`:

```json
{
  "cuenv.executablePath": "/usr/local/bin/cuenv"
}
```

## Troubleshooting

### Extension not activating

The extension activates when:

- A CUE file is opened (`onLanguage:cue`)
- The workspace contains an `env.cue` file

Ensure your project has a valid `env.cue` in the root.

### Tasks not appearing

1. Verify `cuenv task` works in your terminal
2. Check the **Cuenv** output channel for errors (View > Output > select "Cuenv")
3. Ensure `cuenv.executablePath` points to a valid cuenv binary

### Environment variables not loading

1. Verify `cuenv env print` works in your terminal
2. Check that the selected environment exists in your configuration
3. The "Base" environment is always available as the default

## Recommended Extensions

For the best experience, also install:

- **[CUE Language Support](https://marketplace.visualstudio.com/items?itemName=cue-lang.vscode-cue)**: Syntax highlighting, formatting, and validation for CUE files
