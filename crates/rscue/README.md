# Rscue

High-performance, trait-first Rust reimplementation of the [CUE language specification](https://cuelang.org/docs/reference/spec/) evaluator, exporter, validator, and CLI.

Built in Rust (2024 edition, MSRV 1.85), `rscue` uses arena-allocated AST/HIR/evaluation graphs, static dispatch on hot evaluation/encoding loops, zero-copy `ValueView` adapters, and native CUE module & OCI registry resolution (`cue.mod`).

## Workspace Architecture

The workspace is organized into 9 crates, favoring static dispatch (`<T: Trait>`) on hot evaluation/serialization paths and object-safe `dyn Trait` boundaries for CLI/VFS/stdlib plugin surfaces:

| Crate | Responsibility | Key Traits & Types |
| --- | --- | --- |
| [`rscue-core`](crates/core) | Arenas, interning, spans, diagnostics, arbitrary-precision numbers, VFS, and `ValueView` | `Arena`, `Interner` (`FxInterner`), `SourceMap` (`InMemorySourceMap`, `DynSourceMap`), `DiagnosticSink`, `FileSystem` (`OsFileSystem`, `MemoryFileSystem`), `NumericOps` (`CueNumericOps`, `CueInt`, `CueFloat`), `ValueView`, `ValidatorFn`, `ValidatorConstraint` |
| [`rscue-parser`](crates/parser) | UTF-8 lexer with auto-comma insertion, recursive-descent/Pratt parser, arena AST | `Lexer` (`CueLexer`), `TokenStream` (`CueTokenStream`), `Parser` (`CueParser`), `AstArena`, `AstVisitor` |
| [`rscue-loader`](crates/loader) | Package discovery, ancestor inheritance, `@if(...)` build tags, `cue.mod`, and OCI registry fetch/cache | `HeaderScanner` (`FastHeaderScanner`), `ModFileParser` (`CueModFileParser`), `BuildFilter` (`DefaultBuildFilter`), `OciRegistryClient` (`UreqOciRegistryClient`, `OfflineRegistryClient`), `ModuleRegistry` (`CueModuleRegistry`), `PackageLoader` (`CuePackageLoader`, `DefaultCueLoader`) |
| [`rscue-stdlib`](crates/stdlib) | Universe builtins (`and`, `or`, `div`, `mod`, `quo`, `rem`, `len`, `close`, `error`) and 21 standard library packages | `BuiltinFn`, `StdlibPackage`, `StdlibRegistry` (`DefaultStdlibRegistry`) |
| [`rscue-export`](crates/export) | Zero-copy streaming JSON, YAML 1.2, canonical CUE, and raw text encoders | `Exporter`, `DynExporter`, `AnyExporter`, `FormatWriter` (`IoFormatWriter`, `FmtFormatWriter`), `JsonExporter`, `YamlExporter`, `CueExporter`, `TextExporter` |
| [`rscue-hir`](crates/hir) | Lexical/package/universe scope resolution and arena HIR lowering | `ScopeResolver` (`CueScopeResolver`), `Compiler` (`CueCompiler`), `HirArena`, `HirVisitor` |
| [`rscue-evaluator`](crates/evaluator) | Demand-driven lattice unification, closedness, cycles, bounds, defaults, comprehensions | `EvalContext`, `Evaluator`, `Unifier` (`CueUnifier`), `Subsumer` (`CueSubsumer`), `BoundChecker` (`CueBoundChecker`), `ClosednessPolicy` (`CueClosednessPolicy`), `CycleDetector` (`CueCycleDetector`), `DefaultResolver` (`CueDefaultResolver`), `ComprehensionEngine`, `CueEvalEngine`, `CueEvaluator`, `EvaluatedValue`, `ArenaView` |
| [`rscue-cli`](crates/cli) | Native `rscue` CLI binary supporting CUE packages plus JSON/JSONL/YAML data ingestion | `CliCommand` (`EvalCommand`, `ExportCommand`, `VetCommand`, `VersionCommand`), `OutputSink` (`StdoutSink`, `StderrSink`, `FileSink`, `BufferSink`, `SinkFormatWriter`), `DiagnosticRenderer` (`RichDiagnosticRenderer`) |
| [`rscue-conformance`](crates/conformance) | Differential Go `cue` oracle, upstream `txtar` runner, scaling regression harness, and Criterion benchmarks | `TestCaseRunner` (`RscueEvalRunner`, `RscueBinaryRunner`, `RscueStubRunner`), `DiffOracle` (`GoCueOracle`), `PerfScenario`, `ScalingRunner`, `TxtarArchive`, `BaselineReport`, `cue_baseline`, `cue_issues_perf` |

## Build, Test, and CLI Usage

### Build & Test

```bash
# Build the optimized release binary (target/release/rscue)
cargo build --release -p rscue-cli

# Run the full workspace test suite and lint checks
cargo test --workspace -j 1
cargo clippy --workspace --all-targets -- -D warnings

# Run release conformance sweeps, upstream scaling checks, and Criterion benchmarks
cargo test -p rscue-conformance --release -j 1 -- --nocapture
cargo test -p rscue-conformance --release --test cue_issues_perf -j 1 -- --nocapture --test-threads=1
cargo bench -p rscue-conformance --bench cue_baseline -j 1 -- --noplot
cargo bench -p rscue-conformance --bench cue_issues_perf -j 1 -- --noplot
```

### CLI Commands

```text
Usage: rscue [OPTIONS] <COMMAND>

Commands:
  eval     Evaluate, validate, and print a CUE configuration
  export   Evaluate a configuration and export concrete data (JSON by default)
  vet      Validate CUE configurations and data files
  version  Print `rscue` version and build metadata
```

Global flags: `-E, --all-errors`, `-C, --chdir <DIR>`.

* **`rscue eval [OPTIONS] [INPUTS]...`**
  * Defaults to `.`; supports directories, `./...` patterns, `:pkg` qualifiers, `.cue`, `.json`, `.jsonl`/`.ndjson`, and `.yaml`/`.yml` inputs.
  * Flags: `-e, --expression <EXPR>` (repeatable), `-t, --inject <TAG>`, `-T, --inject-vars`, `--out <cue|json|yaml|text>` (default `cue`), `-a, --all`, `-c, --concrete[=true|false]`, `-d, --schema <SCHEMA>`, `-H, --show-hidden`, `-O, --show-optional`, `-A, --show-attributes`, `-o, --outfile <PATH>`, `-p, --package <PKG>`, `--tests`, `--tools`.
* **`rscue export [OPTIONS] [INPUTS]...`**
  * Defaults to `--out json` (4-space pretty JSON).
  * Flags: `--out <json|yaml|cue|text>`, `--compact`, `--escape[=true|false]`, `-e, --expression <EXPR>`, `-t, --inject <TAG>`, `-T, --inject-vars`, `-o, --outfile <PATH>`, `-p, --package <PKG>`, `-d, --schema <SCHEMA>`, `--tests`, `--tools`.
* **`rscue vet [OPTIONS] [INPUTS]...`**
  * Validates CUE packages/files as well as independent JSON/JSONL/YAML documents against CUE schemas or `-d <SCHEMA>`.
  * Flags: `-c, --concrete[=true|false]`, `-d, --schema <SCHEMA>` (repeatable), `-t, --inject <TAG>`, `-T, --inject-vars`, `-p, --package <PKG>`, `--tests`, `--tools`.
* **`rscue version`**
  * Prints `rscue version 0.1.0`, `CUE language version v0.18.0`, and Rust/target metadata.

## Differential Conformance Results

All conformance suites compare `rscue` directly against official Go `/go/bin/cue` (`v0.18.0`).

### Milestone A: Real-World Corpus & Validation Suites

| Suite | Result | Details |
| --- | --- | --- |
| `rawkode-academy` (`baseline.json`) | **87 / 87 (100%)** | 75/75 passing + 12/12 failing exports match Go `cue` structurally |
| `cuenv` (`baseline.json`) | **64 / 64 (100%)** | 58/58 passing + 6/6 failing exports match Go `cue` structurally |
| `intar-dev` (`baseline.json`) | **3 / 4** | 3/3 passing exports match; sole diff is `intar-dev:./ci/` (`tasks."ci-release-plan"`), where Go `cue` (`evalv2` & `evalv3`) drops `#Task`'s `command?: _|_` on `#Script`, whereas `rscue` enforces `"env" & _|_ = _|_` per spec |
| **Milestone A Total (`export` / `eval` / `vet`)** | **154 / 155 (99.4%)** | Export JSON parity **154/155**, `eval` status parity **154/155**, `vet` status parity **154/155** |
| `tartan/cue/types` | **13 / 13** valid, **52 / 52** invalid | 13/13 JSON parity vs Go `cue`; 52/52 invalid cases rejected (`cue` v0.18.0 itself only rejects 51/52) |
| `cuenv/schema-compat` | **14 / 14** accept, **39 / 39** reject | 14/14 JSON parity vs Go `cue`; 39/39 reject schemas rejected |

### Milestone B: Upstream `cuelang/cue` `cue/testdata/` (306 Archives across 17 Categories)

| Mode | Export Parity | Details |
| --- | --- | --- |
| **Raw Go `cue v0.18.0` CLI** | **273 / 303 (90.1%)** | 306 total archives (303 active, 3 `#skip`/no-`.cue` skipped), **0 hangs/overflows**, **246/303** `eval` status parity |
| **With `v0.9.0` `language.version` compat on legacy txtars** | **299 / 303 (98.7%)** | Re-running the 24 `X=expr` prefix-alias + 2 `cue.mod` archives with `language: { version: "v0.9.0" }` matches Go `cue` on **26/26** (`+26, compat_diffs=0`) |

Per-category raw Go `v0.18.0` export parity: `scalars` **3/3**, `lists` **4/4**, `eval` **31/34**, `export` **32/34**, `fulleval` **35/47**, `disjunctions` **8/8**, `comprehensions` **18/18**, `definitions` **32/34**, `references` **7/10**, `resolve` **32/36**, `builtins` **9/10**, `cycle` **24/25**, `choosedefault` **3/3**, `interpolation` **5/5**, `packages` **2/3**, `basicrewrite` **21/22**, `compile` **7/7**.

Remaining 4 non-legacy export diffs: `closedness_or_optional_set` (3 pre-`v0.18` embedding-sibling semantics in standalone files: `export/023`, `definitions/files`, `definitions/issue370`) and `incomplete_or_disjunction` (1 cyclic mutual disjunction fixed point: `cycle/050_resolved_self-reference_cycles_with_disjunctions`).

## Performance Benchmarks (`--release` vs Go `cue v0.18.0`)

Measured on Linux `x86_64` against `/go/bin/cue v0.18.0`.

### CLI 5-Run Median (`target/release/rscue export` vs `/go/bin/cue export --out json`)

| Target | Pre-Opt `rscue` | Optimized `rscue` | Go `cue v0.18.0` | Speedup vs Go |
| --- | --- | --- | --- | --- |
| `intar-dev .` | 560.31 ms | **166.68 ms** | 422.80 ms | **2.54x faster** |
| `rawkode-academy .` | 24.33 ms | **19.43 ms** | 56.95 ms | **2.93x faster** |
| `rawkode-academy ./projects/rawkode.academy/` | 27.98 ms | **20.07 ms** | 63.18 ms | **3.15x faster** |
| `rawkode-academy ./projects/rawkode.academy/website` | 124.93 ms | **46.92 ms** | 142.52 ms | **3.04x faster** |
| `rawkode-academy ./projects/rawkode.academy/platform/courses/` | 88.72 ms | **40.95 ms** | 122.87 ms | **3.00x faster** |
| `rawkode-academy ./projects/tartan` | 74.24 ms | **34.33 ms** | 165.30 ms | **4.81x faster** |
| `cuenv ./examples/ci-aws-secrets/` | 24.21 ms | **16.45 ms** | 52.34 ms | **3.18x faster** |
| `cuenv ./schema/` | 26.83 ms | **18.70 ms** | 64.90 ms | **3.47x faster** |

### Criterion `cue_baseline` (`--bench` profile)

| Target | `rscue_eval` (in-process) | `rscue_cli` (binary) | Go `cue v0.18.0` | Speedup (`eval` / `cli`) |
| --- | --- | --- | --- | --- |
| `intar-dev:.` | **113.73 ms** | **160.02 ms** | 415.12 ms | **3.65x** / **2.59x** |
| `rawkode-academy:.` | **8.81 ms** | **18.34 ms** | 55.33 ms | **6.28x** / **3.02x** |
| `rawkode-academy:./projects/rawkode.academy/` | **9.03 ms** | **18.74 ms** | 57.76 ms | **6.40x** / **3.08x** |
| `cuenv:./examples/ci-aws-secrets/` | **6.72 ms** | **15.59 ms** | 52.17 ms | **7.77x** / **3.35x** |

### 155-Target Parallel Milestone A Export Sweep

- **`RscueEvalRunner` vs `GoCueOracle`**: **3.66 s** vs **29.29 s** (**7.99x faster** aggregate eval time across all 155 baseline targets; down from 17.62 s pre-optimization).

### Upstream `cue-lang/cue` Scaling & Regression Suites (`#4512`, `#4513`, `#4540`, `#4548`)

Measured via `cue_issues_perf` (`--release`, `vet -c=false` 3-run median in-process / 5-run median CLI vs `/go/bin/cue v0.18.0`):

| Issue / Scenario | Depth | `rscue-evaluator` | `rscue-cli` | Go `cue v0.18.0` | Speedup (`eval` / `cli`) |
| --- | ---: | ---: | ---: | ---: | --- |
| [`#4512` `fanin`](https://github.com/cue-lang/cue/issues/4512) | 4 | **0.23 ms** | **5.15 ms** | 9.80 ms | **42.6x** / **1.90x** |
| [`#4512` `fanin`](https://github.com/cue-lang/cue/issues/4512) | 40 | **1.62 ms** | **7.53 ms** | 12.96 ms | **8.00x** / **1.72x** |
| [`#4512` `embedded`](https://github.com/cue-lang/cue/issues/4512) | 4 | **0.42 ms** | **5.07 ms** | 11.61 ms | **27.6x** / **2.29x** |
| [`#4512` `embedded`](https://github.com/cue-lang/cue/issues/4512) | 40 | **2.06 ms** | **8.96 ms** | 13.09 ms | **6.35x** / **1.46x** |
| [`#4512` `union`](https://github.com/cue-lang/cue/issues/4512) | 4 | **1.28 ms** | **6.73 ms** | 19.87 ms | **15.5x** / **2.95x** |
| [`#4512` `union`](https://github.com/cue-lang/cue/issues/4512) | 30 | **6.58 ms** | **17.86 ms** | 661.84 ms | **100.6x** / **37.1x** |
| [`#4513` `forward`](https://github.com/cue-lang/cue/issues/4513) | 8 | **0.79 ms** | **6.08 ms** | 11.27 ms | **14.3x** / **1.85x** |
| [`#4513` `forward`](https://github.com/cue-lang/cue/issues/4513) | 50 | **7.67 ms** | **15.39 ms** | 17.00 ms | **2.22x** / **1.10x** |
| [`#4513` `reverse`](https://github.com/cue-lang/cue/issues/4513) | 8 | **0.83 ms** | **5.85 ms** | 10.53 ms | **12.7x** / **1.80x** |
| [`#4513` `reverse`](https://github.com/cue-lang/cue/issues/4513) | 50 | **6.82 ms** | **12.35 ms** | 14.19 ms | **2.08x** / **1.15x** |
| [`#4540` `inline`](https://github.com/cue-lang/cue/issues/4540) | 4 | **0.19 ms** | **5.23 ms** | 29.03 ms | **152.8x** / **5.55x** |
| [`#4540` `inline`](https://github.com/cue-lang/cue/issues/4540) | 8 | **0.25 ms** | **5.13 ms** | >2,000 ms (timeout) | **>8,000x** / **>389x** |
| [`#4540` `inline`](https://github.com/cue-lang/cue/issues/4540) | 100 | **2.29 ms** | **9.46 ms** | >2,000 ms (timeout) | **>873x** / **>211x** |
| [`#4540` `inline-rev`](https://github.com/cue-lang/cue/issues/4540) | 4 | **0.19 ms** | **4.97 ms** | 24.03 ms | **126.5x** / **4.84x** |
| [`#4540` `inline-rev`](https://github.com/cue-lang/cue/issues/4540) | 8 | **0.30 ms** | **5.04 ms** | >2,000 ms (timeout) | **>6,666x** / **>396x** |
| [`#4540` `inline-rev`](https://github.com/cue-lang/cue/issues/4540) | 100 | **4.06 ms** | **10.82 ms** | >2,000 ms (timeout) | **>492x** / **>184x** |
| [`#4540` `named`](https://github.com/cue-lang/cue/issues/4540) | 4 | **0.18 ms** | **5.01 ms** | 10.09 ms | **56.1x** / **2.01x** |
| [`#4540` `named`](https://github.com/cue-lang/cue/issues/4540) | 100 | **2.28 ms** | **8.64 ms** | 16.65 ms | **7.30x** / **1.93x** |

- **[`cue-lang/cue#4548`](https://github.com/cue-lang/cue/issues/4548) (`let`-conflict suite)**: `rscue` (`rscue-evaluator` and `rscue-cli`) rejects **11 / 11** cases (`compare.cue`, `reversed.cue`, `interpolation.cue`, `number.cue`, `condition.cue`, `clause.cue`, `direct.cue`, `field.cue`, `inline.cue`, `literal.cue`, `letfield.cue`, plus `eval` and `vet -c` on `compare.cue`) with `"conflicting values"`, whereas Go `cue v0.18.0` silently succeeds and drops the conflict on the first **6 / 11** cases.

## Publishing to crates.io

[`.github/workflows/publish.yml`](.github/workflows/publish.yml) publishes the 8 workspace crates (`rscue-core`, `rscue-parser`, `rscue-stdlib`, `rscue-export`, `rscue-hir`, `rscue-loader`, `rscue-evaluator`, and `rscue-cli`) in topological dependency order via `cargo publish --workspace --locked`. `rscue-conformance` is marked `publish = false`.

- **Triggers**:
  - Publishing a GitHub Release (`vX.Y.Z` must match the workspace `version` in `Cargo.toml`).
  - Manual `workflow_dispatch` with `dry_run: true` (default) to run `cargo clippy`, `cargo test --workspace`, and `cargo publish --workspace --dry-run --locked` without uploading.
- **Authentication (`crates-io` GitHub environment + OIDC Trusted Publishing)**:
  - **Initial `0.1.0` bootstrap (local)**: publish the first release locally with `cargo publish --workspace --locked` so all 8 crate entries exist on crates.io.
  - **Trusted Publishing setup**: in each crate's settings on crates.io, add a Trusted Publisher for repository `rawkode/rescue`, workflow `publish.yml`, and environment `crates-io`. No long-lived `CARGO_REGISTRY_TOKEN` secret is needed in GitHub Actions; [`publish.yml`](.github/workflows/publish.yml) exchanges a short-lived OIDC token via `rust-lang/crates-io-auth-action@v1` (`id-token: write`).

## License

Licensed under either of [Apache License, Version 2.0](http://www.apache.org/licenses/LICENSE-2.0) or [MIT License](http://opensource.org/licenses/MIT), at your option.
