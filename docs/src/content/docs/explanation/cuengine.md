---
title: CUE Engine
description: In-process CUE module evaluation on rscue
---

The CUE Engine (`cuengine`) is a Rust crate that evaluates CUE modules in
process, on rscue (`crates/rscue`), the Rust CUE evaluator in this repository.
There is no Go toolchain, no foreign call and no build script. It can be used
independently of the cuenv ecosystem.

## Overview

The engine loads the instances of a CUE module, evaluates each in turn, and
returns their JSON together with the source positions and references callers
ask for. It never adds anything cuenv-specific to the CUE it evaluates; the one
cuenv-shaped feature, naming the items of task sequences, is driven by a field
name the caller passes in.

## Architecture

```text
┌─────────────────┐    ┌──────────────┐    ┌──────────────────────┐
│   Rust Client   │◄──►│   cuengine   │◄──►│  rscue (loader,      │
│   (your app)    │    │              │    │  evaluator, export)  │
└─────────────────┘    └──────────────┘    └──────────────────────┘
```

### Key Components

**Module evaluation** (`src/module.rs`, `src/native/`)
`evaluate_module` plans the evaluation from `ModuleEvalOptions`, loads the
target directories in batches, evaluates them with `rscue-evaluator`, and
exports each instance. Each batch is dropped before the next is loaded, so
memory does not grow with the module. The call runs on a worker thread and
waits at most `CUENV_EVAL_TIMEOUT` seconds. On a timeout it cancels the
evaluation (see Evaluation Timeouts), so the worker does not keep running.

**Source metadata** (`src/native/meta.rs`, `refs.rs`)
With `with_meta` or `with_references`, the evaluator records where each value
was written and which field a value refers to. Field positions come from the
syntax of the instance's files. Definition positions follow CUE's own rule
for where a value comes from: the source of a lone conjunct, the literal that
gives a concrete scalar its value, otherwise the last conjunct. Metadata is
returned as a separate map rather than injected into the JSON values.

**Unification and names** (`src/native/unify.rs`, `names.rs`)
`unify` sources join CUE files of other directories into an instance, and
sequence items are named by evaluating once more with each item's name filled
in. Both work on rscue values; neither rewrites source text.

**Failures** (`src/native/failures.rs`)
A failed instance reports its rendered CUE errors and a list of diagnostics
that are safe to show without the message: an unresolved import (taken from
the loader's typed error, with the import path read from the user's file) and a
file that does not parse (found by parsing it again).

**Error Handling**
Structured error types via `CueEngineError`.

## API Reference

### Module Evaluation (Recommended)

`evaluate_module` is the primary API for evaluating CUE modules. It evaluates an entire module at once, returning all instances for efficient cross-project operations:

```rust
use cuengine::ModuleEvalOptions;
use cuenv_core::ModuleEvaluation;
use cuenv_core::manifest::Project;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = ModuleEvalOptions {
        recursive: true,
        with_meta: true,
        with_references: true,
        ..Default::default()
    };
    let raw = cuengine::evaluate_module(Path::new("./my-module"), "cuenv", Some(&options))?;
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

For simpler single-directory evaluation:

- `evaluate_cue_package(path, package)` → `Result<String>` - Returns raw JSON
- `evaluate_cue_package_typed::<T>(path, package)` → `Result<T>` - Deserializes to type

The package helpers evaluate exactly the requested directory. They discover
the nearest ancestor CUE module for imports; a directory without an ancestor
module is evaluated as a standalone package. Invalid paths and failed
instances return an error.

### CueEngineError

The crate provides structured error types:

```rust
use cuengine::CueEngineError;

// Error variants
match err {
    CueEngineError::Configuration { message } => { /* invalid settings */ }
    CueEngineError::Timeout { message } => { /* evaluation did not finish */ }
    CueEngineError::CueParse { path, message } => { /* CUE syntax/eval error */ }
}
```

**Error constructors**

| Method                                 | Description                             |
| -------------------------------------- | --------------------------------------- |
| `CueEngineError::configuration(msg)`   | Invalid paths, settings, capacity, etc. |
| `CueEngineError::timeout(msg)`         | Evaluation ran out of time              |
| `CueEngineError::cue_parse(path, msg)` | CUE parsing or evaluation failed        |

## Performance Characteristics

The CUE Engine is optimized for:

**Fast Evaluation**

- In-process evaluation: no serialization across a foreign boundary
- Instances evaluated in batches, one batch in memory at a time
- Lazy evaluation where possible

**Memory Efficiency**

- Each batch of instances is released before the next is loaded
- Source positions are only tracked when asked for

**Concurrent Safety**

- Evaluations are independent and can run on any thread
- Roots of one batch evaluate in parallel

## Integration Patterns

### Basic Usage

```rust
use std::path::Path;

fn main() -> cuengine::Result<()> {
    let json = cuengine::evaluate_cue_package(Path::new("./config"), "cuenv")?;
    println!("Config JSON: {json}");
    Ok(())
}
```

### Configuration Validation

```rust
use cuengine::{CueEngineError, Result};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
struct AppConfig {
    name: String,
    env: Option<std::collections::HashMap<String, String>>,
}

fn validate_app_config(dir: &Path) -> Result<()> {
    let config: AppConfig = cuengine::evaluate_cue_package_typed(dir, "cuenv")?;

    if config.env.is_none() {
        return Err(CueEngineError::configuration("env block is required"));
    }

    Ok(())
}
```

### Module-Wide Processing

```rust
use cuengine::ModuleEvalOptions;
use cuenv_core::ModuleEvaluation;
use cuenv_core::manifest::Project;
use std::path::Path;

fn process_all_projects(module_root: &Path) -> Result<Vec<Project>, Box<dyn std::error::Error>> {
    let options = ModuleEvalOptions {
        recursive: true,
        with_meta: true,
        with_references: true,
        ..Default::default()
    };
    let raw = cuengine::evaluate_module(module_root, "cuenv", Some(&options))?;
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

The engine is tested across:

```bash
# Run all engine tests
cargo test -p cuengine

# Run specific test categories
cargo test -p cuengine evaluation
cargo test -p cuengine validation
cargo test -p cuengine error_handling

# Run with debugging output
RUST_LOG=debug cargo test -p cuengine -- --nocapture
```

## Troubleshooting

### Common Issues

**Evaluation Timeouts**
Module evaluation fails with `CUE evaluation timed out after …` when the
evaluation does not finish within the timeout. The default is 60 seconds; set
`CUENV_EVAL_TIMEOUT` to a positive whole number of seconds to change it, for
example `CUENV_EVAL_TIMEOUT=120` on slow CI runners with a cold module cache.
Other non-empty values fail with a configuration error that names the variable.
The timeout exists to stop a hung evaluation, not to bound normal evaluation
time.

A timeout also cancels the evaluation. rscue polls a `CancelToken` (a relaxed
atomic load) at each vertex and expression it evaluates, so a runaway
evaluation unwinds within moments and its memory is released, instead of
continuing on a leaked worker thread. A cancelled evaluation reports
`CueEngineError::Timeout`, never a partial result. Work that is not an
evaluation step is not interrupted: loading files, fetching registry modules,
and a single stdlib call run to completion before the cancellation is seen.

**`field not allowed` that stock `cue` does not report**
Evaluation should accept and reject the same configurations as CUE v0.18. A
value embedded in a definition is part of that definition, so with
`#P: {v, s: c: 3}` the declarations of `v` and the literal admit each other's
nested fields, while a unification outside `#P` still cannot add any. Known
differences are listed in `crates/rscue/AGENTS.md`. If `cue export` accepts a
package that cuenv rejects, and it is not listed there, report it as a bug.

### Debug Mode

Enable debug logging for detailed operation tracing:

```rust
env_logger::init();
log::debug!("CUE evaluation trace enabled");
```

## See Also

- [API Reference](/reference/rust-api/) - Complete API documentation
- [Examples](/reference/examples/) - Usage examples and patterns
