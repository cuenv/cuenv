# Rescue

High-performance, trait-first Rust reimplementation of the [CUE language specification](https://cuelang.org/docs/reference/spec/) evaluator, exporter, validator, and CLI.

Built in Rust (2024 edition, MSRV 1.85), `rescue` uses arena-allocated AST/HIR/evaluation graphs, static dispatch on hot evaluation/encoding loops, zero-copy `ValueView` adapters, and native CUE module & OCI registry resolution (`cue.mod`).

## Workspace Architecture

The workspace is organized into 9 crates, favoring static dispatch (`<T: Trait>`) on hot evaluation/serialization paths and object-safe `dyn Trait` boundaries for CLI/VFS/stdlib plugin surfaces:

| Crate | Responsibility | Key Traits & Types |
| --- | --- | --- |
| [`rescue-core`](crates/rescue-core) | Arenas, interning, spans, diagnostics, arbitrary-precision numbers, VFS, and `ValueView` | `Arena`, `Interner` (`FxInterner`), `SourceMap` (`InMemorySourceMap`, `DynSourceMap`), `DiagnosticSink`, `FileSystem` (`OsFileSystem`, `MemoryFileSystem`), `NumericOps` (`CueNumericOps`, `CueInt`, `CueFloat`), `ValueView`, `ValidatorFn`, `ValidatorConstraint` |
| [`rescue-syntax`](crates/rescue-syntax) | UTF-8 lexer with auto-comma insertion, recursive-descent/Pratt parser, arena AST | `Lexer` (`CueLexer`), `TokenStream` (`CueTokenStream`), `Parser` (`CueParser`), `AstArena`, `AstVisitor` |
| [`rescue-loader`](crates/rescue-loader) | Package discovery, ancestor inheritance, `@if(...)` build tags, `cue.mod`, and OCI registry fetch/cache | `HeaderScanner` (`FastHeaderScanner`), `ModFileParser` (`CueModFileParser`), `BuildFilter` (`DefaultBuildFilter`), `OciRegistryClient` (`UreqOciRegistryClient`, `OfflineRegistryClient`), `ModuleRegistry` (`CueModuleRegistry`), `PackageLoader` (`CuePackageLoader`, `DefaultCueLoader`) |
| [`rescue-stdlib`](crates/rescue-stdlib) | Universe builtins (`and`, `or`, `div`, `mod`, `quo`, `rem`, `len`, `close`, `error`) and 21 standard library packages | `BuiltinFn`, `StdlibPackage`, `StdlibRegistry` (`DefaultStdlibRegistry`) |
| [`rescue-export`](crates/rescue-export) | Zero-copy streaming JSON, YAML 1.2, canonical CUE, and raw text encoders | `Exporter`, `DynExporter`, `AnyExporter`, `FormatWriter` (`IoFormatWriter`, `FmtFormatWriter`), `JsonExporter`, `YamlExporter`, `CueExporter`, `TextExporter` |
| [`rescue-hir`](crates/rescue-hir) | Lexical/package/universe scope resolution and arena HIR lowering | `ScopeResolver` (`CueScopeResolver`), `Compiler` (`CueCompiler`), `HirArena`, `HirVisitor` |
| [`rescue-eval`](crates/rescue-eval) | Demand-driven lattice unification, closedness, cycles, bounds, defaults, comprehensions | `EvalContext`, `Evaluator`, `Unifier` (`CueUnifier`), `Subsumer` (`CueSubsumer`), `BoundChecker` (`CueBoundChecker`), `ClosednessPolicy` (`CueClosednessPolicy`), `CycleDetector` (`CueCycleDetector`), `DefaultResolver` (`CueDefaultResolver`), `ComprehensionEngine`, `CueEvalEngine`, `CueEvaluator`, `EvaluatedValue`, `ArenaView` |
| [`rescue-cli`](crates/rescue-cli) | Native `rescue` CLI binary supporting CUE packages plus JSON/JSONL/YAML data ingestion | `CliCommand` (`EvalCommand`, `ExportCommand`, `VetCommand`, `VersionCommand`), `OutputSink` (`StdoutSink`, `StderrSink`, `FileSink`, `BufferSink`, `SinkFormatWriter`), `DiagnosticRenderer` (`RichDiagnosticRenderer`) |
| [`rescue-conformance`](crates/rescue-conformance) | Differential Go `cue` oracle, upstream `txtar` runner, and Criterion benchmark harness | `TestCaseRunner` (`RescueEvalRunner`, `RescueBinaryRunner`, `RescueStubRunner`), `DiffOracle` (`GoCueOracle`), `TxtarArchive`, `BaselineReport`, `cue_baseline` |

## Build, Test, and CLI Usage

### Build & Test

```bash
# Build the optimized release binary (target/release/rescue)
cargo build --release -p rescue-cli

# Run the full workspace test suite and lint checks
cargo test --workspace -j 1
cargo clippy --workspace --all-targets -- -D warnings

# Run release conformance sweeps and Criterion benchmarks
cargo test -p rescue-conformance --release -j 1 -- --nocapture
cargo bench -p rescue-conformance --bench cue_baseline -j 1 -- --noplot
```

### CLI Commands

```text
Usage: rescue [OPTIONS] <COMMAND>

Commands:
  eval     Evaluate, validate, and print a CUE configuration
  export   Evaluate a configuration and export concrete data (JSON by default)
  vet      Validate CUE configurations and data files
  version  Print `rescue` version and build metadata
```

Global flags: `-E, --all-errors`, `-C, --chdir <DIR>`.

* **`rescue eval [OPTIONS] [INPUTS]...`**
  * Defaults to `.`; supports directories, `./...` patterns, `:pkg` qualifiers, `.cue`, `.json`, `.jsonl`/`.ndjson`, and `.yaml`/`.yml` inputs.
  * Flags: `-e, --expression <EXPR>` (repeatable), `-t, --inject <TAG>`, `-T, --inject-vars`, `--out <cue|json|yaml|text>` (default `cue`), `-a, --all`, `-c, --concrete[=true|false]`, `-d, --schema <SCHEMA>`, `-H, --show-hidden`, `-O, --show-optional`, `-A, --show-attributes`, `-o, --outfile <PATH>`, `-p, --package <PKG>`, `--tests`, `--tools`.
* **`rescue export [OPTIONS] [INPUTS]...`**
  * Defaults to `--out json` (4-space pretty JSON).
  * Flags: `--out <json|yaml|cue|text>`, `--compact`, `--escape[=true|false]`, `-e, --expression <EXPR>`, `-t, --inject <TAG>`, `-T, --inject-vars`, `-o, --outfile <PATH>`, `-p, --package <PKG>`, `-d, --schema <SCHEMA>`, `--tests`, `--tools`.
* **`rescue vet [OPTIONS] [INPUTS]...`**
  * Validates CUE packages/files as well as independent JSON/JSONL/YAML documents against CUE schemas or `-d <SCHEMA>`.
  * Flags: `-c, --concrete[=true|false]`, `-d, --schema <SCHEMA>` (repeatable), `-t, --inject <TAG>`, `-T, --inject-vars`, `-p, --package <PKG>`, `--tests`, `--tools`.
* **`rescue version`**
  * Prints `rescue version 0.1.0`, `CUE language version v0.18.0`, and Rust/target metadata.

## Differential Conformance Results

All conformance suites compare `rescue` directly against official Go `/go/bin/cue` (`v0.18.0`).

### Milestone A: Real-World Corpus & Validation Suites

| Suite | Result | Details |
| --- | --- | --- |
| `rawkode-academy` (`baseline.json`) | **87 / 87 (100%)** | 75/75 passing + 12/12 failing exports match Go `cue` structurally |
| `cuenv` (`baseline.json`) | **64 / 64 (100%)** | 58/58 passing + 6/6 failing exports match Go `cue` structurally |
| `intar-dev` (`baseline.json`) | **3 / 4** | 3/3 passing exports match; sole diff is `intar-dev:./ci/` (`tasks."ci-release-plan"`), where Go `cue` (`evalv2` & `evalv3`) drops `#Task`'s `command?: _|_` on `#Script`, whereas `rescue` enforces `"env" & _|_ = _|_` per spec |
| **Milestone A Total (`export` / `eval` / `vet`)** | **154 / 155 (99.4%)** | Export JSON parity **154/155**, `eval` status parity **154/155**, `vet` status parity **154/155** |
| `tartan/cue/types` | **13 / 13** valid, **52 / 52** invalid | 13/13 JSON parity vs Go `cue`; 52/52 invalid cases rejected (`cue` v0.18.0 itself only rejects 51/52) |
| `cuenv/schema-compat` | **14 / 14** accept, **39 / 39** reject | 14/14 JSON parity vs Go `cue`; 39/39 reject schemas rejected |

### Milestone B: Upstream `cuelang/cue` `cue/testdata/` (306 Archives across 17 Categories)

| Mode | Export Parity | Details |
| --- | --- | --- |
| **Raw Go `cue v0.18.0` CLI** | **273 / 303 (90.1%)** | 306 total archives (303 active, 3 `#skip`/no-`.cue` skipped), **0 hangs/overflows**, **245/303** `eval` status parity |
| **With `v0.9.0` `language.version` compat on legacy txtars** | **299 / 303 (98.7%)** | Re-running the 24 `X=expr` prefix-alias + 2 `cue.mod` archives with `language: { version: "v0.9.0" }` matches Go `cue` on **26/26** (`+26, compat_diffs=0`) |

Per-category raw Go `v0.18.0` export parity: `scalars` **3/3**, `lists` **4/4**, `eval` **31/34**, `export` **32/34**, `fulleval` **35/47**, `disjunctions` **8/8**, `comprehensions` **18/18**, `definitions` **32/34**, `references` **7/10**, `resolve` **32/36**, `builtins` **9/10**, `cycle` **24/25**, `choosedefault` **3/3**, `interpolation` **5/5**, `packages` **2/3**, `basicrewrite` **21/22**, `compile` **7/7**.

Remaining 4 non-legacy export diffs: `closedness_or_optional_set` (3 pre-`v0.18` embedding-sibling semantics in standalone files: `export/023`, `definitions/files`, `definitions/issue370`) and `incomplete_or_disjunction` (1 cyclic mutual disjunction fixed point: `cycle/050_resolved_self-reference_cycles_with_disjunctions`).

## Performance Benchmarks (`--release` vs Go `cue v0.18.0`)

Measured on Linux `x86_64` against `/go/bin/cue v0.18.0`.

### CLI 5-Run Median (`target/release/rescue export` vs `/go/bin/cue export --out json`)

| Target | Pre-Opt `rescue` | Optimized `rescue` | Go `cue v0.18.0` | Speedup vs Go |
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

| Target | `rescue_eval` (in-process) | `rescue_cli` (binary) | Go `cue v0.18.0` | Speedup (`eval` / `cli`) |
| --- | --- | --- | --- | --- |
| `intar-dev:.` | **113.73 ms** | **160.02 ms** | 415.12 ms | **3.65x** / **2.59x** |
| `rawkode-academy:.` | **8.81 ms** | **18.34 ms** | 55.33 ms | **6.28x** / **3.02x** |
| `rawkode-academy:./projects/rawkode.academy/` | **9.03 ms** | **18.74 ms** | 57.76 ms | **6.40x** / **3.08x** |
| `cuenv:./examples/ci-aws-secrets/` | **6.72 ms** | **15.59 ms** | 52.17 ms | **7.77x** / **3.35x** |

### 155-Target Parallel Milestone A Export Sweep

- **`RescueEvalRunner` vs `GoCueOracle`**: **4.40 s** vs **31.96 s** (**7.27x faster** overall across all 155 baseline targets; down from 17.62 s pre-optimization).

## License

Licensed under either of [Apache License, Version 2.0](http://www.apache.org/licenses/LICENSE-2.0) or [MIT License](http://opensource.org/licenses/MIT), at your option.
