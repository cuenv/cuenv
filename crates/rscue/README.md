# rscue

A fast, standalone Rust implementation of the [CUE](https://cuelang.org/) configuration language evaluator, validator, exporter, and CLI.

`rscue` aims to bring native speed, low memory overhead, and easy Rust library embedding to CUE workflows—from validating schemas in CI to evaluating large monorepos.

## Highlights

- **Fast evaluation & linear graph scaling**: Evaluates real-world monorepo packages **2.2x–6.0x faster** (and multi-package `./...` trees up to **54.8x faster**) than the Go `cue` CLI while avoiding exponential blowups on deep typed dependency graphs.
- **Native module & registry support**: Understands `cue.mod/module.cue`, ancestor-directory package inheritance, `@if(...)` build tags, local CUE module caches, and OCI registry fetching.
- **Multiple export formats**: Outputs JSON, YAML, canonical CUE, or raw text, and supports validating external `.json`, `.jsonl`, and `.yaml` data files against CUE schemas.
- **Broad standard library**: Includes universe builtins (`len`, `close`, `and`, `or`, `div`, `mod`, `quo`, `rem`, `error`) and 21 standard library packages (`strings`, `list`, `struct`, `encoding/{json,yaml,base64,hex,csv}`, `regexp`, `strconv`, `math`, `math/bits`, `path`, `net`, `time`, `crypto/{sha256,sha512,md5}`, `uuid`, `html`, `text/template`).
- **Embeddable in Rust**: Split into clean library crates with zero-copy value inspection traits so tools can embed CUE evaluation directly without shelling out.

## Installation

Install the CLI from crates.io (once published):

```bash
cargo install rscue-cli
```

Or build from source (requires Rust `1.100+`):

```bash
git clone https://github.com/rawkode/rscue.git
cd rscue
cargo build --release -p rscue-cli
# Binary is at target/release/rscue
```

## CLI Quick Start

```bash
# Export a CUE package as JSON (defaults to `.`)
rscue export .

# Export a specific path as YAML, or extract a single expression
rscue export --out yaml ./services/api
rscue eval -e env.production ./projects/web

# Inject @tag(...) values at evaluation time
rscue export -t env=production -t region=eu-west .

# Validate a CUE package or check JSON/YAML data against a CUE schema
rscue vet .
rscue vet schema.cue data.json
rscue vet -d '#Config' schema.cue config.yaml

# Print version information
rscue version
```

### Subcommands & Common Flags

| Command | Purpose | Default Output |
| --- | --- | --- |
| `rscue eval [INPUTS]...` | Evaluate, validate, and inspect CUE values or schemas | CUE |
| `rscue export [INPUTS]...` | Evaluate and export concrete configuration data | JSON |
| `rscue vet [INPUTS]...` | Validate CUE packages or JSON/JSONL/YAML data files | Exit code / diagnostics |
| `rscue version` | Print `rscue` version and build metadata | Text |

Common options include `-e, --expression <EXPR>`, `-t, --inject <TAG>`, `-T, --inject-vars`, `--out <json|yaml|cue|text>`, `-c, --concrete`, `-d, --schema <SCHEMA>`, `-p, --package <PKG>`, `-C, --chdir <DIR>`, `-o, --outfile <PATH>`, and `-a, --all`. Run `rscue <command> --help` for full details.

## Library Usage (Rust)

Add `rscue-evaluator` and `rscue-export` to your `Cargo.toml`, then evaluate CUE sources or directories in-process:

```rust
use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_export::export_json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let evaluator = CueEvaluator::new();
    let output = evaluator.eval_source(
        r#"
        app: "api"
        port: *8080 | int
        url: "https://example.com:\(port)"
        "#,
        &EvalOptions::default(),
    )?;

    let json = export_json(&output.value)?;
    println!("{json}");
    Ok(())
}
```

Use `evaluator.eval_dir(work_dir, &["."], &EvalOptions::default())` to load full `cue.mod` modules and ancestor-inherited packages from disk.

## Performance

CLI wall-clock medians (`rscue export` vs Go `cue export --out json` `v0.18.0` on Linux `x86_64`, measured on commit `2b96988` with mimalloc, wildcard build/dependency pruning, parallel `./...` loading/evaluation with shared dependency pre-evaluation, `Arc`-shared HIR, lazy stdlib, and unification/export-freeze optimizations):

| Benchmark | `rscue` | Go `cue` | Speedup |
| --- | ---: | ---: | --- |
| `rawkode-academy` root (`.:cuenv`) | **15.72 ms** | 34.72 ms | **2.2x faster** |
| `rawkode-academy` website | **18.88 ms** | 100.64 ms | **5.3x faster** |
| `rawkode-academy` courses | **19.93 ms** | 81.81 ms | **4.1x faster** |
| `rawkode-academy` tartan | **16.67 ms** | 99.27 ms | **6.0x faster** |
| `rawkode-academy` `./projects/rawkode.academy/...` | **84.95 ms** | 4,650.89 ms | **54.8x faster** |
| `cuenv` schema | **9.60 ms** | 33.37 ms | **3.5x faster** |
| `cuenv` `examples/ci-aws-secrets` | **9.18 ms** | 25.51 ms | **2.8x faster** |
| Deep union chain (`#4512`, depth 30) | **9.80 ms** | 401.63 ms | **41.0x faster** |
| Inline union chain (`#4540`, depth 100) | **7.58 ms** | >1,500 ms (timeout) | **>197x faster** |

## Compatibility & Status

- **CUE version tracking**: `rscue 0.18.x` tracks CUE `v0.18`, using patch bumps (`0.18.1`, `0.18.2`, ...) for `rscue` fixes and upstream CUE `v0.18.x` parity updates, and minor bumps (`0.19.0`) when targeting new CUE language versions.
- **Tested against real projects**: Produces matching export/validation results across `rawkode-academy`, `cuenv`, `intar-dev`, and upstream `cuelang/cue` evaluation test suites (299/303 passing under CUE language compatibility mode, with zero hangs or stack overflows).
- **What is not implemented yet**: Formatting and tooling commands (`fmt`, `def`, `trim`, `fix`, `import`, `cmd` / `tool/*` workflows, `mod`, `lsp`), `encoding/{toml,jsonschema,openapi,protobuf}`, and strict rejection of legacy pre-v0.18 `X=expr` prefix aliases when `language.version >= v0.18.0`.

## Crates

| Crate | Description |
| --- | --- |
| [`rscue-cli`](crates/cli) | Command-line binary (`rscue`) for `eval`, `export`, `vet`, and `version` |
| [`rscue-evaluator`](crates/evaluator) | Demand-driven CUE lattice evaluator, unification, closedness, cycles, and comprehensions |
| [`rscue-parser`](crates/parser) | Fast UTF-8 lexer, arena AST, and CUE parser |
| [`rscue-hir`](crates/hir) | Scope resolution and HIR lowering |
| [`rscue-loader`](crates/loader) | `cue.mod` discovery, package loading, build tags, and OCI registry client |
| [`rscue-stdlib`](crates/stdlib) | Universe builtins and 21 CUE standard library packages |
| [`rscue-export`](crates/export) | Streaming JSON, YAML, CUE, and plain-text exporters |
| [`rscue-core`](crates/core) | Core traits, arenas, interning, diagnostics, arbitrary-precision numbers, and VFS |

## Contributing

See [AGENTS.md](AGENTS.md) for workspace architecture, trait conventions, conformance suites, benchmark harnesses, and release/crates.io publishing workflows.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
