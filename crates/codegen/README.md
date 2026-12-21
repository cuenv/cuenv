# cuenv-codegen

Syncs the files declared in a project's `codegen` configuration to disk. This is the engine behind `cuenv sync codegen`.

## What it does

Given a deserialized `cuenv_manifest::CodegenConfig`, `sync_files`:

- writes **managed** files every time, so they always match the configuration;
- creates **scaffold** files once and never overwrites them afterwards;
- re-indents JSON content and lints it when the file opts in with `lint.enabled`;
- keeps the `cuenv codegen` section of `.gitignore` in step with the files that set `gitignore: true`;
- reports drift in `check` and `diff` modes instead of writing, and previews changes in dry-run mode.

```rust
use cuenv_codegen::{SyncOptions, SyncRequest, sync_files};
use cuenv_core::DryRun;
use std::path::Path;

let result = sync_files(&SyncRequest {
    project_root: Path::new("."),
    project_name: "my-service",
    codegen_config: &codegen_config,
    options: SyncOptions { dry_run: DryRun::No, check: false, diff: false },
})?;
```

## What it does not do

CUE evaluation and running the project's configured formatters live in the `cuenv` CLI, which needs the project environment for both. The schema is in `schema/codegen/codegen.cue`; the configuration types are in `cuenv-manifest`.

See the [codegen explanation](../../docs/src/content/docs/explanation/cuenv-codegen.md) and `examples/codegen-hello`.
