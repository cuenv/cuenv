# AGENTS.md — Engineering & Automation Guide

This document holds the architectural rules, trait map, conformance baselines, benchmark commands, and release mechanics for contributors and coding agents working on `rscue`. For user-facing installation, CLI usage, and overview, see [README.md](README.md).

## 1. Design & Coding Rules

1. **Always use traits at subsystem boundaries.**
   - Favor **static dispatch** (`<T: Trait>` / `impl Trait`) on hot paths (lexing, interning, arena access, numeric ops, scope resolution, HIR lowering, unification, evaluation, and streaming export) to avoid virtual-call overhead.
   - Use **object-safe `dyn Trait`** only at cold boundaries (CLI command dispatch, VFS, diagnostic sinks, stdlib plugin registry/validators, conformance runners).
2. **Performance-first data structures.**
   - Use `VecArena<I, T>` with `u32` typed `Idx` handles, `FxInterner` (`LabelId(u32)` encoding `LabelKind` + `PkgId` scope for package-private `_`/`_#` fields), `SmallVec` for conjuncts/disjuncts/small field lists, `FxHashMap`, `Arc` CoW sharing for structural DAG values, lazy topological export sorting, lazy `field_index` hash map allocation (linear scan for `<= 8` fields), and regex/closed-def/unification memo caches.
   - Preserve the release profile in `Cargo.toml` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`).
   - Keep the `32 MiB` scoped worker stack in `crates/evaluator/src/session.rs` and `16 MiB` Rayon stack in `crates/conformance/tests/` so deep acyclic evaluation chains never overflow default thread stacks.
3. **CI-safe tests.**
   - Differential/corpus tests referencing `/home/antigravity/fixtures/*` or `/go/bin/cue` **must** guard on directory/binary existence (`if !path.is_dir() { return; }` / `Path::new("/go/bin/cue").exists()`) so `cargo test --workspace` succeeds on clean GitHub Actions runners without local fixtures.
4. **Git workflow.**
   - Use Conventional Commits (`feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `ci`, `chore`) scoped to logical changes (`feat(evaluator): ...`, `test(conformance): ...`, `ci(publish): ...`).
   - Keep `Cargo.lock` synced whenever crate manifests or dependencies change (`--locked` must always pass).

## 2. Workspace Architecture & Trait Map

Nine crates under `crates/` (MSRV `1.100`, Rust `2024` edition):

| Crate | Directory | Role | Key Traits & Types |
| --- | --- | --- | --- |
| `rscue-core` | [`crates/core`](crates/core) | Arenas, interning, spans, diagnostics, arbitrary-precision numbers, VFS, `ValueView` | `Arena`, `SliceArena`, `Idx`, `Interner` (`FxInterner`, `LabelId`, `PkgId`), `Spanned`, `SourceFile`, `SourceMap` (`InMemorySourceMap`, `DynSourceMap`), `DiagnosticSink` (`VecDiagnosticSink`), `FileSystem` (`OsFileSystem`, `MemoryFileSystem`), `FileMetadata`, `NumericOps` (`CueNumericOps`, `CueInt`, `CueFloat`), `ValueView`, `ValidatorFn`, `ValidatorConstraint`, `CancelToken` |
| `rscue-parser` | [`crates/parser`](crates/parser) | Zero-copy UTF-8 lexer with auto-comma insertion, recursive-descent/Pratt parser, arena AST | `Lexer` (`CueLexer`), `TokenStream` (`CueTokenStream`), `Parser` (`CueParser`), `AstArena`, `AstVisitor` |
| `rscue-loader` | [`crates/loader`](crates/loader) | Package discovery, ancestor inheritance, `@if(...)` tags, `modload` dependency tidying, `module` paths, `semver`, `cueversion`, module zip creation, Git-backed module publishing, module mirroring, `module.cue` fixing and editing, OCI registry push, fetch, cache, and auth (`logins.json`, Docker credentials) | `HeaderScanner` (`FastHeaderScanner`), `ModFileParser` (`CueModFileParser`: `parse_mod_file`, `parse_strict`, `parse_non_strict`, `parse_local`), `SourceKind`, `Registry` (`CacheRegistry`), `BuildFilter` (`DefaultBuildFilter`), `OciRegistryClient` (`UreqOciRegistryClient`, `OfflineRegistryClient`), `OciPushClient` (`UreqOciRegistryClient`), `OciMirrorSource` and `OciMirrorDestination` (`UreqOciRegistryClient`), `modzip::File`, `modzip::CheckedFiles`, `modzip::create` / `modzip::create_from_dir`, `Vcs` (`GitVcs`), `VcsStatus`, `publish::Metadata`, `PublishMode`, `PublishOutcome`, `PublishedModule`, `mirror::MirrorOptions`, `mirror::mirror_version`, `modedit::fix_legacy`, `modedit::ModuleEdit`, `modedit::edit_module_files` (`edit_module_file`, `edit_local_module_file`, `LocalChange`), `ModuleRegistry` (`CueModuleRegistry`), `PackageLoader` (`CuePackageLoader`, `DefaultCueLoader`), `CredentialHelper` (`ExecCredentialHelper`), `DockerConfig`, `CueLogins`, `RegistryOAuth`, `auth::Environment` |
| `rscue-stdlib` | [`crates/stdlib`](crates/stdlib) | Universe builtins (`and`, `or`, `div`, `mod`, `quo`, `rem`, `len`, `close`, `error`) and 21 stdlib packages | `BuiltinFn`, `StdlibPackage`, `StdlibRegistry` (`DefaultStdlibRegistry`) |
| `rscue-export` | [`crates/export`](crates/export) | Zero-copy streaming JSON, YAML 1.2, canonical CUE, and text encoders | `Exporter`, `DynExporter`, `AnyExporter`, `FormatWriter` (`IoFormatWriter`, `FmtFormatWriter`), `ExportOptions`, `JsonExporter`, `YamlExporter`, `CueExporter`, `TextExporter` |
| `rscue-hir` | [`crates/hir`](crates/hir) | Lexical/package/universe scope resolution and arena HIR lowering | `ScopeResolver` (`CueScopeResolver`), `Compiler` (`CueCompiler`), `HirArena`, `HirVisitor` |
| `rscue-evaluator` | [`crates/evaluator`](crates/evaluator) | Demand-driven lattice unification, closedness, cycles, bounds, defaults, comprehensions | `EvalContext`, `Evaluator`, `Unifier` (`CueUnifier`), `Subsumer` (`CueSubsumer`), `BoundChecker` (`CueBoundChecker`), `ClosednessPolicy` (`CueClosednessPolicy`), `CycleDetector` (`CueCycleDetector`), `DefaultResolver` (`CueDefaultResolver`), `ComprehensionEngine`, `CueEvalEngine`, `CueEvaluator`, `EvaluatedValue`, `ArenaView` |
| `rscue-cli` | [`crates/cli`](crates/cli) | Native `rscue` CLI binary supporting CUE packages plus JSON/JSONL/YAML data ingestion | `CliCommand` (`EvalCommand`, `ExportCommand`, `VetCommand`, `VersionCommand`, `LoginCommand`, `ModInitCommand`, `ModResolveCommand`, `ModTidyCommand`, `ModGetCommand`, `ModMirrorCommand`, `ModPublishCommand`, `ModFixCommand`, `ModEditCommand`), `OutputSink` (`StdoutSink`, `StderrSink`, `FileSink`, `BufferSink`, `SinkFormatWriter`), `DiagnosticRenderer` (`RichDiagnosticRenderer`) |
| `rscue-conformance` | [`crates/conformance`](crates/conformance) | Internal conformance suite (`publish = false`): Go `cue` oracle, `txtar` runner, scaling harness, Criterion benches | `TestCaseRunner` (`RscueEvalRunner`, `RscueBinaryRunner`, `RscueStubRunner`), `DiffOracle` (`GoCueOracle`), `PerfScenario`, `ScalingRunner`, `TxtarArchive`, `BaselineReport`, `cue_baseline`, `cue_issues_perf` |

### Crate Dependency DAG

```text
rscue-core
 ├── rscue-parser ──▶ rscue-hir ──┐
 ├── rscue-loader ────────────────┼──▶ rscue-evaluator ──▶ rscue-cli
 ├── rscue-stdlib ────────────────┘          ▲
 └── rscue-export ───────────────────────────┘
      (all crates tested by rscue-conformance)
```

## 3. Verification, Conformance, & Benchmarking Commands

On 2-vCPU environments, pass `-j 1` to keep peak memory bounded during `--release` LTO and test runs:

```bash
# Lint and unit/integration suite
cargo clippy --workspace --all-targets -j 1 -- -D warnings
cargo test --workspace -j 1

# Optimized release binary (target/release/rscue)
cargo build --release -p rscue-cli -j 1

# Differential & scaling conformance suites (requires /home/antigravity/fixtures/* and /go/bin/cue)
cargo test -p rscue-conformance --release -j 1 -- --nocapture
cargo test -p rscue-conformance --release --test milestone_a -j 1 -- --nocapture
cargo test -p rscue-conformance --release --test milestone_b -j 1 -- --nocapture
cargo test -p rscue-conformance --release --test cue_issues_perf -j 1 -- --nocapture --test-threads=1

# Closedness differential corpus (812 cases, expectations from stock `cue` v0.18.0; the Rust test needs no `cue`)
cargo test -p rscue-evaluator --test closedness_differential -j 1
python3 -I scripts/closedness_corpus.py check --cue /path/to/cue   # re-verifies the committed expectations against stock cue
python3 -I scripts/closedness_corpus.py generate --cue /path/to/cue # after adding cases to the script

# Criterion benchmark suites (smoke check with `-- --test`, full run with `-- --noplot`)
cargo bench -p rscue-conformance --bench cue_baseline -j 1 -- --test
cargo bench -p rscue-conformance --bench cue_issues_perf -j 1 -- --test
```

## 4. Recorded Differential & Benchmark Baselines

All conformance baselines compare against `/go/bin/cue` (`v0.18.0`) using fixtures cloned in `/home/antigravity/fixtures/` (`rawkode-academy`, `cuenv`, `intar-dev`, `cue`) and `/home/antigravity/fixtures/baseline.json`.

### Milestone A: Monorepo & Validation Parity

| Suite | Result | Notes |
| --- | --- | --- |
| `rawkode-academy` (`baseline.json`) | **87 / 87 (100%)** | 75/75 passing + 12/12 failing exports match Go `cue` structurally |
| `cuenv` (`baseline.json`) | **64 / 64 (100%)** | 58/58 passing + 6/6 failing exports match Go `cue` structurally |
| `intar-dev` (`baseline.json`) | **3 / 4** | 3/3 passing exports match; sole diff is `intar-dev:./ci/` (`tasks."ci-release-plan"`), where Go `cue` (`evalv2` & `evalv3`) drops `#Task`'s `command?: _|_` on `#Script`, whereas `rscue` enforces `"env" & _|_ = _|_` per spec |
| **Milestone A Aggregate** | **154 / 155 (99.4%)** | Export JSON parity **154/155**, `eval` status parity **154/155**, `vet` status parity **154/155**; aggregate sweep **3.66 s** (`RscueEvalRunner`) vs **29.29 s** (`GoCueOracle`) = **7.99x faster** (down from 17.62 s pre-optimization) |
| `tartan/cue/types` | **13 / 13** valid, **52 / 52** invalid | 13/13 JSON parity vs Go `cue`; 52/52 invalid cases rejected (`cue` v0.18.0 itself rejects 51/52) |
| `cuenv/schema-compat` | **14 / 14** accept, **39 / 39** reject | 14/14 JSON parity vs Go `cue`; 39/39 reject schemas rejected |

### Milestone B: Upstream `cuelang/cue` `cue/testdata/` (306 Archives, 17 Categories)

- **Raw Go `cue v0.18.0` CLI**: **273 / 303 (90.1%)** export parity (306 total archives: 303 active, 3 `#skip`/no-`.cue` skipped, **0 hangs/overflows**), **246 / 303** `eval` status parity.
- **With `v0.9.0` `language.version` compat on 26 legacy txtars**: **299 / 303 (98.7%)** (`+26, compat_diffs=0` across 24 `X=expr` prefix-alias + 2 `cue.mod` archives).
- **Per-category raw Go `v0.18.0` export parity**: `scalars` **3/3**, `lists` **4/4**, `eval` **31/34**, `export` **32/34**, `fulleval` **35/47**, `disjunctions` **8/8**, `comprehensions` **18/18**, `definitions` **32/34**, `references` **7/10**, `resolve` **32/36**, `builtins` **9/10**, `cycle` **24/25**, `choosedefault` **3/3**, `interpolation` **5/5**, `packages` **2/3**, `basicrewrite` **21/22**, `compile` **7/7**.
- **Remaining 4 non-legacy export diffs**: `closedness_or_optional_set` (3 pre-`v0.18` embedding-sibling cases in standalone files: `export/023`, `definitions/files`, `definitions/issue370`) and `incomplete_or_disjunction` (1 cyclic mutual disjunction fixed point: `cycle/050_resolved_self-reference_cycles_with_disjunctions`).
- **Known closedness gap (embedded definitions)**: Go `v0.18.0` leaves the nested structs of `#Def & {…}` open after the unification (`(#A & {}).t & #G`); rscue does the same (`Vertex::open_after_eval`). Go also accepts `m: {#Meta}, v: m.meta & {extra: 1}`, `#D: {#Meta}, d: #D & {}, v: d.meta & {extra: 1}` and `{#Meta}.meta & {extra: 1}`, which rscue still rejects; nothing in cuenv's schema or in Rawkode Academy or Waddle needs them.
- **Known closedness gap (combined definitions)**: `#P: {s: {a: 1, b: 2}}, #Q: {s: {a: 1}}, x: #P & #Q` is an error in Go `v0.18.0` (`x.s.b: field not allowed`); rscue accepts it, because both operands of `&` share one closed group.
- **`close(#Def)`** (fixed, issue 945): it closes the outermost struct only. The structs `#Def` declares inline stay open (`#P: {s: {a: 1}}, x: close(#P) & {s: {z: 1}}` is valid), while structs behind a reference to another definition stay closed. The close-call recipe turns `RecursiveClosed` parts into `ShallowClosed` (one part) or `CloseCall` (several). Known gap: `#W: close(#P)` declared inside a definition (`closedef_*_def_wrap` in the corpus).
- **Incomplete values embedded in a struct** (fixed, issue 939): an embedded value that is only incomplete (a non-concrete `json.Marshal`, say) keeps the struct incomplete instead of being dropped, so the definition evaluates once the value becomes concrete.
- **Scalar embedded in a definition** (fixed, issue 940): `#S: {_c: {"c"}, out: _c + "x"}, s: #S` collapses the embedded scalar the way a plain struct does. Known gap (issue 941): an embedded disjunction of scalars such as `{*"a" | "b"}` (`scalar_default_*`).
- **Export and vet accept open lists** (fixed, issue 938): `x: [...int]` and `[1, ...]` are valid data, as in stock CUE.
- **Struct field order** (issue 944): the three RKA `platform/*` targets differ from stock CUE only in key order, from the comprehension scheduler in `engine/comprehension_order.rs` (a guard on a default-valued field that yields through an inner `for` is placed after the regular fields by stock CUE).
- **Stock CUE's own testdata** is a second oracle: `cue/testdata` and `internal/core/*/testdata` in the `cuelang.org/go` module, 1144 txtar files, are run through `rscue export` and compared with `cue export`. Combined-definitions work (issue 937) must keep `eval/issue2235.txtar` accepted; a rule that stops two definitions sharing a closed group rejects it.
- **Closedness after `#Def & {…}`** (fixed): once a definition is unified with a struct literal, the nested structs the definition declares inline lose the closedness they inherited from it (`(#A & {}).t & {extra: 1}` with `#A: {t: {x: 1}}`), as in Go `v0.18.0`. Closedness a field owns stays: a `close(...)` call, or a reference to a definition (`#A: {t: close({x: 1})}`, `#C: close({x: 1}), #A: {t: #C}`, `#Good: {...}, y: #Good & {v: #C}`). `Vertex::open_after_eval` used to drop every closed set, so a `close(...)` value reached through an open definition accepted fields Go rejects (the repro in issue 929, where a `#Closed | #Scoped` disjunction arm lost its closedness). It now drops only the sets with `from_enclosing_def`. The disjunction was incidental, and this has nothing to do with the combined-definitions gap above. Covered by `evaluator/tests/closedness_differential.rs`.

### Detailed Benchmark Reference (`--release` vs `/go/bin/cue v0.18.0`)

**CLI 5-run median (`target/release/rscue export` vs `/go/bin/cue export --out json`):**

| Target | Pre-Opt `rscue` | Optimized `rscue` | Go `cue v0.18.0` | Speedup vs Go |
| --- | ---: | ---: | ---: | --- |
| `intar-dev .` | 560.31 ms | **166.68 ms** | 422.80 ms | **2.54x** |
| `rawkode-academy .` | 24.33 ms | **19.43 ms** | 56.95 ms | **2.93x** |
| `rawkode-academy ./projects/rawkode.academy/` | 27.98 ms | **20.07 ms** | 63.18 ms | **3.15x** |
| `rawkode-academy ./projects/rawkode.academy/website` | 124.93 ms | **46.92 ms** | 142.52 ms | **3.04x** |
| `rawkode-academy ./projects/rawkode.academy/platform/courses/` | 88.72 ms | **40.95 ms** | 122.87 ms | **3.00x** |
| `rawkode-academy ./projects/tartan` | 74.24 ms | **34.33 ms** | 165.30 ms | **4.81x** |
| `cuenv ./examples/ci-aws-secrets/` | 24.21 ms | **16.45 ms** | 52.34 ms | **3.18x** |
| `cuenv ./schema/` | 26.83 ms | **18.70 ms** | 64.90 ms | **3.47x** |

**Criterion `cue_baseline` (`--bench` profile):**

| Target | `rscue_eval` (in-process) | `rscue_cli` (binary) | Go `cue v0.18.0` | Speedup (`eval` / `cli`) |
| --- | ---: | ---: | ---: | --- |
| `intar-dev:.` | **113.73 ms** | **160.02 ms** | 415.12 ms | **3.65x** / **2.59x** |
| `rawkode-academy:.` | **8.81 ms** | **18.34 ms** | 55.33 ms | **6.28x** / **3.02x** |
| `rawkode-academy:./projects/rawkode.academy/` | **9.03 ms** | **18.74 ms** | 57.76 ms | **6.40x** / **3.08x** |
| `cuenv:./examples/ci-aws-secrets/` | **6.72 ms** | **15.59 ms** | 52.17 ms | **7.77x** / **3.35x** |

**`cue-lang/cue` issue scaling suites (`cue_issues_perf`, `vet -c=false`, 3-run median in-process / 5-run median CLI):**

| Scenario | Depth | `rscue-evaluator` | `rscue-cli` | Go `cue v0.18.0` | Speedup (`eval` / `cli`) |
| --- | ---: | ---: | ---: | ---: | --- |
| `#4512` `fanin` | 4 → 40 | 0.23 → **1.62 ms** | 5.15 → **7.53 ms** | 9.80 → 12.96 ms | **8.00x** / **1.72x** (d=40) |
| `#4512` `embedded` | 4 → 40 | 0.42 → **2.06 ms** | 5.07 → **8.96 ms** | 11.61 → 13.09 ms | **6.35x** / **1.46x** (d=40) |
| `#4512` `union` | 4 → 30 | 1.28 → **6.58 ms** | 6.73 → **17.86 ms** | 19.87 → 661.84 ms | **100.6x** / **37.1x** (d=30) |
| `#4513` `forward` | 8 → 50 | 0.79 → **7.67 ms** | 6.08 → **15.39 ms** | 11.27 → 17.00 ms | **2.22x** / **1.10x** (d=50) |
| `#4513` `reverse` | 8 → 50 | 0.83 → **6.82 ms** | 5.85 → **12.35 ms** | 10.53 → 14.19 ms | **2.08x** / **1.15x** (d=50) |
| `#4540` `inline` | 4 / 8 / 100 | 0.19 / 0.25 / **2.29 ms** | 5.23 / 5.13 / **9.46 ms** | 29.03 / >2000ms TO | **>873x** / **>211x** (d=100) |
| `#4540` `inline-rev` | 4 / 8 / 100 | 0.19 / 0.30 / **4.06 ms** | 4.97 / 5.04 / **10.82 ms** | 24.03 / >2000ms TO | **>492x** / **>184x** (d=100) |
| `#4540` `named` | 4 → 100 | 0.18 → **2.28 ms** | 5.01 → **8.64 ms** | 10.09 → 16.65 ms | **7.30x** / **1.93x** (d=100) |
| `#4548` `let`-conflicts | 11 cases | **11 / 11 rejected** | **11 / 11 rejected** | 5 / 11 rejected (6 silent pass bugs) | Spec parity preserved |

## 5. Release & Crates.io Publishing

- [`.github/workflows/publish.yml`](.github/workflows/publish.yml) publishes the 8 workspace crates (`rscue-core`, `rscue-parser`, `rscue-stdlib`, `rscue-export`, `rscue-hir`, `rscue-loader`, `rscue-evaluator`, `rscue-cli`) in topological dependency order via `cargo publish --workspace --locked` (`rscue-conformance` has `publish = false`).
- **Triggers**:
  - `release: types: [published]`: tag `vX.Y.Z` must match `[workspace.package].version` in `Cargo.toml`.
  - `workflow_dispatch`: `dry_run: true` (default) runs `verify` (`cargo clippy`, `cargo test --workspace`, `cargo publish --workspace --dry-run --locked`) without uploading.
- **Versioning policy**: `0.<cue-minor>.<rscue-patch>` tracks CUE's minor language line (`0.18.x` tracks CUE `v0.18`). Patch releases (`0.18.1`, `0.18.2`, ...) increment monotonically for both `rscue` fixes and upstream CUE `v0.18.y` parity updates (updating `LANGUAGE_VERSION` in [`crates/loader/src/cueversion.rs`](crates/loader/src/cueversion.rs) when targeting a new upstream patch), and minor bumps (`0.19.0`) align with targeting CUE `v0.19`.
- **Version bumps**: update `[workspace.package].version` and all 7 internal entries under `[workspace.dependencies]` in root `Cargo.toml`, refresh `Cargo.lock` (`cargo check --workspace`), and validate with `cargo publish --workspace --dry-run --locked -j 1`.
- **OIDC Trusted Publishing**:
  1. Initial `0.18.0` crates (aligned with targeted CUE `v0.18.0`) must be published once locally (`cargo publish --workspace --locked`) so crates.io entries exist.
  2. Configure Trusted Publishing on each of the 8 crates on crates.io (`rawkode/rscue`, workflow `publish.yml`, environment `crates-io`) and create GitHub environment `crates-io`.
  3. `publish.yml` uses `rust-lang/crates-io-auth-action@v1` (`id-token: write`) with no static `CARGO_REGISTRY_TOKEN` secret.
