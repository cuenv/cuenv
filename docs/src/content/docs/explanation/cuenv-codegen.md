---
title: cuenv-codegen
description: Code generation and project scaffolding from CUE templates
---

The `cuenv-codegen` crate syncs the files declared in a project's `codegen` configuration to disk, behind `cuenv sync codegen`. It supports both managed (regenerated) and scaffolded (created once) file modes with language-specific formatting.

## Overview

Codegen enables you to:

- Generate project files from CUE configuration
- Use language-specific schemas with formatting defaults
- Choose between managed (always regenerated) and scaffold (create once) modes
- Integrate file generation with gitignore management
- Preview changes with dry-run mode

## Architecture

```text
┌──────────────┐   ┌────────────────────┐   ┌──────────────────────┐
│  env.cue     │──►│  cuenv CLI         │──►│  cuenv-codegen       │
│  (codegen    │   │  evaluates CUE and │   │  sync_files(): writes│
│   config)    │   │  loads the Project │   │  files, .gitignore,  │
└──────────────┘   └────────────────────┘   │  check and diff      │
                            │               └──────────────────────┘
                            ▼
                   ┌────────────────────┐
                   │  Project formatters│
                   │  run on written    │
                   │  files (CLI)       │
                   └────────────────────┘
```

The CLI evaluates CUE and deserializes the project into the `cuenv-manifest`
types. `cuenv-codegen` owns everything between the deserialized configuration
and the files on disk. Running the project's configured formatters needs the
project environment, so that step stays in the `cuenv` crate
(`crates/cuenv/src/commands/sync/functions/codegen.rs`).

### Key Components

**CodegenConfig** (`cuenv-manifest`)
The deserialized `codegen` field: file definitions and optional context data.

**ProjectFile** (`cuenv-manifest`)
A file definition with content, language, mode, and formatting options.

**FileMode** (`cuenv-manifest`)
Determines whether a file is managed (always regenerated) or scaffolded (created once).

**sync_files** (`cuenv-codegen`)
Writes the files, updates the `cuenv codegen` section of `.gitignore`, and reports drift in check and diff modes.

## Schema Reference

### #Codegen

The top-level codegen configuration:

```cue
#Codegen: {
    files:    [string]: gen.#ProjectFile  // Files to generate (path → definition)
    context?: {...}                        // Optional struct passed into templates
}
```

| Field     | Type                      | Description                           |
| --------- | ------------------------- | ------------------------------------- |
| `files`   | `map[string]#ProjectFile` | Map of file paths to file definitions |
| `context` | struct (optional)         | Context data available for templating. A string or list is rejected. |

### #ProjectFile

Base schema for all file definitions:

```cue
#ProjectFile: {
    content:    string
    language:   string
    mode:       "managed" | "scaffold" | *"managed"
    gitignore:  bool  // Defaults based on mode
    format?:    #FormatConfig
    lint?:      #LintConfig
}
```

| Field       | Type            | Default     | Description                        |
| ----------- | --------------- | ----------- | ---------------------------------- |
| `content`   | `string`        | required    | The file content to generate       |
| `language`  | `string`        | required    | Language identifier for formatting |
| `mode`      | `string`        | `"managed"` | Generation mode                    |
| `gitignore` | `bool`          | mode-based  | Whether to add to `.gitignore`     |
| `format`    | `#FormatConfig` | optional    | Formatting configuration           |
| `lint`      | `#LintConfig`   | optional    | Linting configuration              |

### File Modes

| Mode       | Description                                        | gitignore Default |
| ---------- | -------------------------------------------------- | ----------------- |
| `managed`  | Always regenerated when `cuenv sync codegen` runs  | `true`            |
| `scaffold` | Only created if file doesn't exist; user owns it   | `false`           |

### #FormatConfig

Formatting options available for all file types:

```cue
format: {
    indent:         "space" | "tab"
    indentSize?:    int & >=1 & <=8
    lineWidth?:     int & >=60 & <=200
    trailingComma?: "none" | "all" | "es5"
    semicolons?:    bool
    quotes?:        "single" | "double"
}
```

## Language Schemas

Use language-specific schemas for type-safe formatting defaults:

### TypeScript / JavaScript

```cue
import gen "github.com/cuenv/cuenv/schema/codegen"

gen.#TypeScriptFile & {
    content: """
        export const greeting = "Hello, world!";
        """
}
```

| Field                  | Default    | Description             |
| ---------------------- | ---------- | ----------------------- |
| `format.indent`        | `"space"`  | Indentation character   |
| `format.indentSize`    | `2`        | Spaces per indent level |
| `format.lineWidth`     | `100`      | Maximum line width      |
| `format.trailingComma` | `"all"`    | Trailing comma style    |
| `format.semicolons`    | `true`     | Include semicolons      |
| `format.quotes`        | `"double"` | Quote style             |

### Rust

```cue
gen.#RustFile & {
    content: """
        fn main() {
            println!("Hello, world!");
        }
        """
}
```

| Field               | Default   | Description                   |
| ------------------- | --------- | ----------------------------- |
| `format.indent`     | `"space"` | Indentation (Rust convention) |
| `format.indentSize` | `4`       | Spaces per indent level       |
| `format.lineWidth`  | `100`     | Maximum line width            |

### Go

```cue
gen.#GoFile & {
    content: """
        package main

        func main() {
            fmt.Println("Hello, world!")
        }
        """
}
```

| Field               | Default | Description         |
| ------------------- | ------- | ------------------- |
| `format.indent`     | `"tab"` | Go convention: tabs |
| `format.indentSize` | `8`     | Tab width           |

### Python

```cue
gen.#PythonFile & {
    content: """
        def main():
            print("Hello, world!")
        """
}
```

| Field               | Default   | Description             |
| ------------------- | --------- | ----------------------- |
| `format.indent`     | `"space"` | PEP 8 convention        |
| `format.indentSize` | `4`       | Spaces per indent level |
| `format.lineWidth`  | `88`      | Black formatter default |

### JSON / JSONC

```cue
gen.#JSONFile & {
    content: """
        {"name": "my-project", "version": "1.0.0"}
        """
}
```

Use `#JSONCFile` for JSON with comments (e.g., `tsconfig.json`).

### YAML / TOML

```cue
gen.#YAMLFile & {
    content: """
        name: my-project
        version: 1.0.0
        """
}
```

### All Available Schemas

| Schema             | Language     | Indent Default | Notes                     |
| ------------------ | ------------ | -------------- | ------------------------- |
| `#TypeScriptFile`  | `typescript` | 2 spaces       | Prettier-style options    |
| `#JavaScriptFile`  | `javascript` | 2 spaces       | ES formatting defaults    |
| `#JSONFile`        | `json`       | 2 spaces       | Strict JSON               |
| `#JSONCFile`       | `jsonc`      | 2 spaces       | JSON with comments        |
| `#YAMLFile`        | `yaml`       | 2 spaces       | YAML files                |
| `#TOMLFile`        | `toml`       | 2 spaces       | TOML files                |
| `#RustFile`        | `rust`       | 4 spaces       | Rust line width default   |
| `#GoFile`          | `go`         | tabs           | Go convention             |
| `#PythonFile`      | `python`     | 4 spaces       | Black-compatible defaults |
| `#MarkdownFile`    | `markdown`   | 2 spaces       | Documentation             |
| `#ShellScriptFile` | `shell`      | 2 spaces       | Shell scripts             |
| `#DockerfileFile`  | `dockerfile` | 4 spaces       | Dockerfiles               |
| `#NixFile`         | `nix`        | 2 spaces       | Nix expressions           |

## Rust API Reference

### sync_files

Sync one project's generated files:

```rust
use cuenv_codegen::{SyncOptions, SyncRequest, sync_files};
use cuenv_core::DryRun;
use std::path::Path;

let result = sync_files(&SyncRequest {
    project_root: Path::new("./my-project"),
    project_name: "my-project",
    codegen_config: &codegen_config, // cuenv_manifest::CodegenConfig
    options: SyncOptions {
        dry_run: DryRun::No,
        check: false, // true: report drift without writing
        diff: false,  // true: also render unified diffs (implies check)
    },
})?;

println!("{}", result.output);
```

### SyncResult

| Field           | Description                                                        |
| --------------- | ------------------------------------------------------------------ |
| `output`        | One line per file, plus `--diff` hunks                             |
| `written_files` | Files written to disk (empty in dry-run, check and diff modes)     |
| `drift_paths`   | Paths found missing or stale; only populated in check and diff modes |

Per-file output lines are `Generated`, `Scaffolded`, `Skipped (exists)`,
`Would create`, `Would update`, `Would scaffold`, `OK`, `Out of sync`,
`Missing` and `Missing scaffold`.

## Integration Patterns

### Basic Project Setup

```cue
import "github.com/cuenv/cuenv/schema"
import gen "github.com/cuenv/cuenv/schema/codegen"

schema.#Project & {
    name: "my-service"

    codegen: {
        files: {
            "package.json": gen.#JSONFile & {
                mode: "managed"
                content: """
                    {
                      "name": "my-service",
                      "version": "1.0.0",
                      "type": "module"
                    }
                    """
            }

            "src/index.ts": gen.#TypeScriptFile & {
                mode: "scaffold"
                content: """
                    console.log("Hello, world!");
                    """
            }
        }
    }
}
```

### Using Context for Templating

```cue
schema.#Project & {
    name: "my-service"

    codegen: {
        context: {
            serviceName: "users"
            port: 3000
        }

        files: {
            "src/config.ts": gen.#TypeScriptFile & {
                content: """
                    export const config = {
                      serviceName: "\(context.serviceName)",
                      port: \(context.port),
                    };
                    """
            }
        }
    }
}
```

### gitignore Integration

Files with `gitignore: true` are automatically added to `.gitignore`:

```cue
codegen: {
    files: {
        // Managed files default to gitignore: true
        "dist/bundle.js": gen.#JavaScriptFile & {
            mode: "managed"  // gitignore: true by default
            content: "..."
        }

        // Scaffold files default to gitignore: false
        "src/main.ts": gen.#TypeScriptFile & {
            mode: "scaffold"  // gitignore: false by default
            content: "..."
        }

        // Override defaults explicitly
        "generated/types.ts": gen.#TypeScriptFile & {
            mode: "managed"
            gitignore: false  // Commit this generated file
            content: "..."
        }
    }
}
```

## Testing

```bash
# Run all codegen tests
cuenv exec -- cargo test -p cuenv-codegen

# Smoke test the CLI path
cuenv exec -- cargo run -- sync codegen --check --path examples/codegen-hello --package examples
```

## See Also

- [How-to: Codegen](/how-to/codegen/) - Using codegen with cuenv
- [cuenv-ignore](/explanation/cuenv-ignore/) - Generate ignore files
- [cuenv-codeowners](/explanation/cuenv-codeowners/) - Generate CODEOWNERS files
- [API Reference](/reference/rust-api/) - Complete API documentation
