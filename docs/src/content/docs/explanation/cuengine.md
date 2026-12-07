---
title: CUE Engine
description: Standalone Go-Rust FFI bridge for CUE evaluation
---

The CUE Engine (`cuengine`) is a standalone Rust crate providing fast and reliable CUE evaluation through an FFI interface to the Go CUE library. It can be used independently of the cuenv ecosystem.

## Overview

The CUE engine connects Rust to CUE's constraint-based configuration language. It provides a high-level API for evaluating CUE expressions, validating configurations, and extracting structured data for the rest of cuenv.

## Architecture

```text
┌─────────────────┐    ┌──────────────┐    ┌─────────────┐
│   Rust Client   │◄──►│   cuengine   │◄──►│  Go CUE     │
│   (your app)    │    │   (FFI Layer) │    │  Evaluator  │
└─────────────────┘    └──────────────┘    └─────────────┘
```

### Key Components

**FFI Wrapper**
Provides a safe Rust interface to the Go CUE evaluation engine using CGO.

**Memory Management**
Implements RAII patterns for automatic cleanup of Go-allocated memory.

**Error Handling**
Provides structured error types via `CueEngineError` with proper error codes.

**JSON Bridge**
Handles serialization/deserialization between Rust and Go data structures.

**Go Bridge Package**
Keeps `bridge.go` focused on exported cgo functions and evaluation
orchestration. Source metadata/reference extraction lives in `metadata.go`, and
clean CUE-to-JSON value rendering lives in `values.go`. Metadata is returned as
a separate map rather than injected inline into JSON values. When a schema
constraint unifies with a reference, the bridge retains the reference if the
conjunction identifies one value; it leaves ambiguous conjunctions unresolved.
The build script
compiles every non-test Go file in `crates/cuengine`. Build-script failures are
reported through ordinary `Result` errors so missing Cargo environment, stale
prebuilt artifact copies, unsupported cross-compilation targets, and Go build
failures stay explicit without broad panic/expect lint allowances.

Module evaluation is split into four Rust-side phases: C string preparation,
a blocking FFI worker thread, timeout-aware result receipt, and bridge-envelope
parsing. Bridge-envelope parsing validates the Go bridge protocol version
before accepting payloads, so incompatible bridge responses fail at the FFI
boundary instead of flowing into module deserialization. Keeping those phases
separate makes the Go boundary, timeout behavior, and response decoding
auditable without changing the public API.
The envelope and its `ok` payload are read in one typed pass, with no copy of
the response text. A response that does not read as the expected payload is
then told apart from a broken envelope or an incompatible protocol version, so
each reports its own cause. cuengine never uses `serde_json::value::RawValue`
and the workspace does not enable serde_json's `raw_value` feature: exported
data is user data, and a CUE field may be named like one of serde_json's
private keys (`$serde_json::private::RawValue`). When a caller needs a value's
exact spelling, for example a decimal that does not fit an `f64` (kept
instance text, frozen results, exact scalar fills), a small scanner finds
member boundaries in text that has already been read as valid JSON, so no key
or value is ever special.
Unsafe Rust in the production crate is scoped to the FFI boundary itself:
extern declarations, raw Go bridge calls, bridge-owned C string wrapping, and
checked string extraction each carry local lint expectations with concrete
reasons. The crate no longer relies on broad `unsafe_code`,
`missing_safety_doc`, or `missing_panics_doc` allowances.

Unit tests assert returned bridge data directly instead of printing successful
FFI diagnostics. Integration tests keep FFI-unavailable paths quiet and return
`Result` from filesystem, thread-join, and performance-sample setup instead of
depending on stdout diagnostics.
Environment parsing tests keep FFI-unavailable paths quiet through tracing and
return `Result` from filesystem/JSON setup rather than dumping JSON to stdout.
FFI edge-case tests exercise malformed inputs and report unexpected setup or
evaluation failures.
Module-evaluation fixture tests return `Result` from setup/evaluation helpers
instead of carrying file-level expect allowances.
CUE evaluation benchmarks keep fixture setup explicit as `Result` values and
pass those results through Criterion helpers instead of using benchmark-wide
unwrap/expect allowances.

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
- `get_bridge_version()` → `Result<String>` - Bridge diagnostics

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
    CueEngineError::Ffi { function, message } => { /* FFI operation failed */ }
    CueEngineError::CueParse { path, message } => { /* CUE syntax/eval error */ }
}
```

**Error constructors**

| Method                                 | Description                             |
| -------------------------------------- | --------------------------------------- |
| `CueEngineError::configuration(msg)`   | Invalid paths, settings, capacity, etc. |
| `CueEngineError::ffi(fn_name, msg)`    | FFI operation failed                    |
| `CueEngineError::cue_parse(path, msg)` | CUE parsing or evaluation failed        |

## Performance Characteristics

The CUE Engine is optimized for:

**Fast Evaluation**

- Minimal FFI overhead through efficient serialization
- Reusable evaluation contexts for batch operations
- Lazy evaluation where possible

**Memory Efficiency**

- Automatic cleanup of Go-allocated memory
- Streaming support for large configurations
- Configurable memory limits

**Concurrent Safety**

- Thread-safe evaluation contexts
- Parallel validation support
- Lock-free read operations where possible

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

**FFI Initialization Errors**
Ensure the Go bridge library is properly built and accessible.

**Memory Leaks**
The FFI bridge uses RAII wrappers (`CStringPtr`) to automatically free Go-allocated memory when results go out of scope. Ensure evaluation results are not held longer than necessary.
Tests that construct mock `CStringPtr` values must allocate strings through the
C allocator, such as `libc::strdup`, so `cue_free_string` releases memory with
the matching allocator. Do not wrap Rust-owned `CString::into_raw()` pointers in
`CStringPtr` unless the wrapper is explicitly forgotten and the pointer is
returned to `CString::from_raw()`.

**Evaluation Timeouts**
Module evaluation fails with `CUE evaluation timed out after …` when the Go
bridge does not answer within the timeout. The default is 60 seconds; set
`CUENV_EVAL_TIMEOUT` to a positive whole number of seconds to change it, for
example `CUENV_EVAL_TIMEOUT=120` on slow CI runners with a cold module cache.
Other non-empty values fail with a configuration error that names the variable.
The timeout exists to stop a hung evaluation, not to bound normal evaluation
time.

**Version Mismatches**
Use `get_bridge_version()` to verify Rust/Go component compatibility.

### Debug Mode

Enable debug logging for detailed operation tracing:

```rust
env_logger::init();
log::debug!("CUE evaluation trace enabled");
```

## See Also

- [API Reference](/reference/rust-api/) - Complete API documentation
- [Examples](/reference/examples/) - Usage examples and patterns
