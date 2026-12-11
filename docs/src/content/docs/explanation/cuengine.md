---
title: CUE Engine
description: Pure-Rust CUE evaluation engine powered by rscue inside cuenv-core::cue
---

cuenv evaluates CUE configurations in pure Rust through `cuenv_core::cue` (`crates/core/src/cue/`), powered by the `rscue` crates. It requires no Go toolchain or CGO bridge.

## Overview

The `cuenv_core::cue` module connects cuenv to CUE's constraint-based configuration language. It provides a high-level Rust API for loading CUE modules, evaluating expressions, validating configurations, extracting source metadata and references, and exporting structured JSON for the rest of cuenv.

## Architecture

```text
┌─────────────────┐    ┌─────────────────────┐    ┌──────────────────────────┐
│   Rust Client   │◄──►│  cuenv_core::cue    │◄──►│  rscue (Pure-Rust CUE)   │
│   (cuenv/app)   │    │  (crates/core/cue)  │    │  loader · hir · eval     │
└─────────────────┘    └─────────────────────┘    └──────────────────────────┘
```

### Key Components

**Bounded Module Loader (`vfs.rs`, `directories.rs`)**
Loads CUE packages and OCI registry dependencies via `rscue-loader` and `BoundedOsFileSystem`, enforcing module boundaries, `exclude_directories`, and optional overlays.

**Pure-Rust Compiler & Evaluator (`engine.rs`, `task_names.rs`)**
Compiles loaded packages to HIR (`rscue-hir`), evaluates CUE lattices (`rscue-evaluator`), injects hidden `_name` fills for sequence tasks (`schema.#TaskSequence`), and supports `unify` sources for merging global and local packages.

**Metadata & Reference Extraction (`metadata.rs`, `sources.rs`)**
Extracts field source positions and unambiguous CUE reference paths into a separate `meta` map rather than injecting them inline into JSON values. When a schema constraint unifies with a reference, `metadata.rs` retains the reference if the conjunction identifies one value; it leaves ambiguous conjunctions unresolved. `instance_sources` and `instance_sources_with` report transitive file and import dependencies without full evaluation.

**Export & Projection (`export.rs`, `paths.rs`)**
Handles lenient, strict, and path-projected JSON export (`export_paths`, `presence_paths`, `concrete_paths`) via `rscue-export`. When a caller needs exact decimal spellings that `serde_json`'s default number representation would round, `InstanceText::Kept` retains the exported JSON text per instance.

**Error Handling (`error.rs`)**
Provides structured error types via `CueEngineError` with `FailedInstance` and `Diagnostic` records (`Import` and `Syntax` diagnostics with file, line, and column).

Module evaluation runs on a dedicated worker thread with a 32 MiB stack (`EVAL_WORKER_STACK_BYTES`) and a configurable timeout (`CUENV_EVAL_TIMEOUT`, defaulting to 60 seconds via `DEFAULT_MODULE_EVAL_TIMEOUT`). Each instance is evaluated and exported independently before moving to the next, keeping memory usage bounded across large modules.

## API Reference

### Module Evaluation (Recommended)

`evaluate_module` is the primary API for evaluating CUE modules. It evaluates an entire module at once, returning all instances for efficient cross-project operations:

```rust
use cuenv_core::ModuleEvaluation;
use cuenv_core::cue::{ModuleEvalOptions, evaluate_module};
use cuenv_core::manifest::Project;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = ModuleEvalOptions {
        recursive: true,
        with_meta: true,
        with_references: true,
        ..Default::default()
    };
    let raw = evaluate_module(Path::new("./my-module"), "cuenv", Some(&options))?;
    let references = raw.meta.into_iter()
        .filter_map(|(path, meta)| meta.reference.map(|reference| (path, reference)))
        .collect();
    let module = ModuleEvaluation::from_raw(
        Path::new("./my-module").to_path_buf(),
        raw.instances,
        cuenv_core::module::ModuleEvaluationOptions {
            project_paths: raw.projects,
            references: Some(references),
        },
    );

    let instance = module.get(Path::new("my-project")).ok_or("project not found")?;
    let project: Project = instance.deserialize()?;
    println!("Loaded project: {}", project.name);

    for instance in module.projects() {
        println!("Project at: {}", instance.path.display());
    }
    Ok(())
}
```

### Free Functions

For simpler single-directory or single-file evaluation:

- `evaluate_cue_package(path, package)` → `Result<String>` - Returns exported JSON text
- `evaluate_cue_package_typed::<T>(path, package)` → `Result<T>` - Deserializes to type
- `evaluate_cue_file(path)` → `Result<serde_json::Value>` - Evaluates a single `.cue` file
- `get_bridge_version()` → `Result<String>` - Returns the evaluator version string (`"bridge/1 (rscue ...)"`)

The package helpers evaluate exactly the requested directory. They discover
the nearest ancestor CUE module for imports; a directory without an ancestor
module is evaluated as a standalone package. Invalid paths and failed
instances return an error.

### CueEngineError

The module provides structured error types:

```rust
use cuenv_core::cue::CueEngineError;

match err {
    CueEngineError::FrozenWorker { reason } => { /* worker timeout/capacity failure */ }
    CueEngineError::Configuration { message } => { /* invalid settings or options */ }
    CueEngineError::CueParse { path, message, failures } => { /* CUE syntax/eval error */ }
    _ => {}
}
```

**Error constructors**

| Method                                              | Description                             |
| --------------------------------------------------- | --------------------------------------- |
| `CueEngineError::configuration(msg)`                | Invalid paths, settings, options, etc.  |
| `CueEngineError::cue_parse(path, msg)`              | CUE parsing or evaluation failed        |
| `CueEngineError::cue_parse_failed(path, msg, list)` | CUE evaluation failed with instance diagnostics |

## Performance Characteristics

Pure-Rust evaluation via `rscue` provides:

**No FFI Overhead**

- Direct in-process Rust parsing, compilation, and lattice evaluation
- No CGO compilation or cross-language serialization envelope

**Memory Efficiency**

- Arena-backed AST/HIR (`rscue-parser`, `rscue-hir`)
- Per-instance evaluation and export so large modules are not held in memory all at once
- Optional `InstanceText::Kept` only when callers require exact decimal JSON text

**Concurrent Safety**

- Thread-safe evaluation contexts with bounded worker stack size
- Timeout-guarded execution via `CUENV_EVAL_TIMEOUT`

## Integration Patterns

### Basic Usage

```rust
use cuenv_core::cue;
use std::path::Path;

fn main() -> cue::Result<()> {
    let json = cue::evaluate_cue_package(Path::new("./config"), "cuenv")?;
    println!("Config JSON: {json}");
    Ok(())
}
```

### Configuration Validation

```rust
use cuenv_core::cue::{self, CueEngineError, Result};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
struct AppConfig {
    name: String,
    env: Option<std::collections::HashMap<String, String>>,
}

fn validate_app_config(dir: &Path) -> Result<()> {
    let config: AppConfig = cue::evaluate_cue_package_typed(dir, "cuenv")?;

    if config.env.is_none() {
        return Err(CueEngineError::configuration("env block is required"));
    }

    Ok(())
}
```

### Module-Wide Processing

```rust
use cuenv_core::ModuleEvaluation;
use cuenv_core::cue::{ModuleEvalOptions, evaluate_module};
use cuenv_core::manifest::Project;
use std::path::Path;

fn process_all_projects(module_root: &Path) -> Result<Vec<Project>, Box<dyn std::error::Error>> {
    let options = ModuleEvalOptions {
        recursive: true,
        with_meta: true,
        with_references: true,
        ..Default::default()
    };
    let raw = evaluate_module(module_root, "cuenv", Some(&options))?;
    let references = raw.meta.into_iter()
        .filter_map(|(path, meta)| meta.reference.map(|reference| (path, reference)))
        .collect();
    let module = ModuleEvaluation::from_raw(
        module_root.to_path_buf(),
        raw.instances,
        cuenv_core::module::ModuleEvaluationOptions {
            project_paths: raw.projects,
            references: Some(references),
        },
    );

    let mut projects = Vec::new();
    for instance in module.projects() {
        projects.push(instance.deserialize::<Project>()?);
    }

    Ok(projects)
}
```

## Testing

The CUE engine is tested inside `cuenv-core`:

```bash
# Run all cuenv-core tests (including pure-Rust CUE evaluation)
cargo test -p cuenv-core

# Run specific CUE evaluation test suites
cargo test -p cuenv-core --test integration_tests
cargo test -p cuenv-core --test evaluation_option_tests
cargo test -p cuenv-core --test ffi_edge_cases

# Run with debugging output
RUST_LOG=debug cargo test -p cuenv-core -- --nocapture
```

## Troubleshooting

### Common Issues

**Evaluation Timeouts**
Module evaluation fails with `CUE evaluation timed out after …` when the worker
thread does not finish within the timeout. The default is 60 seconds; set
`CUENV_EVAL_TIMEOUT` to a positive whole number of seconds to change it, for
example `CUENV_EVAL_TIMEOUT=120` on slow CI runners with a cold module cache.
Other non-empty values fail with a configuration error that names the variable.
The timeout exists to stop a hung evaluation, not to bound normal evaluation
time.

**Evaluator Diagnostics**
Use `get_bridge_version()` to inspect the active `rscue` evaluator version string.

### Debug Mode

Enable debug logging via `tracing` (`RUST_LOG=cuenv_core=debug` or `RUST_LOG=debug`) to inspect module loading and evaluation timings.

## See Also

- [API Reference](/reference/rust-api/) - Complete API documentation
- [Examples](/reference/examples/) - Usage examples and patterns
