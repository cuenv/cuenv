# cuenv - CUE-Powered Environment Management & Build Toolchain

**ALWAYS follow these instructions first and fallback to search or bash commands only when you encounter unexpected information that does not match the info here.**

cuenv is a pure-Rust application that provides type-safe environment management and task orchestration using the CUE configuration language. It consists of core domain logic and a pure-Rust CUE evaluation engine (`cuenv_core::cue`, powered by `rscue`), manifest DTOs (`cuenv-manifest`), task execution (`cuenv-task-exec`), and the CLI interface (`cuenv`).

## Working Effectively

### Bootstrap and Build

Run these commands in order to get a working development environment:

**CRITICAL BUILD TIMING:** Build takes 1.5-2 minutes for debug, 45+ seconds for release. Tests take 45-60 seconds. **NEVER CANCEL** these operations. Set timeouts to 120+ minutes for builds, 60+ minutes for tests.

```bash
# Build the entire workspace (NEVER CANCEL - takes 90+ seconds)
cargo build --workspace --all-features

# Build release version (NEVER CANCEL - takes 45+ seconds)
cargo build --release --workspace

# Run all tests (NEVER CANCEL - takes 45-60 seconds)
cargo test --workspace

# Run tests with library-only (faster, 30+ seconds)
cargo test --lib --workspace
```

### Code Quality and Formatting

```bash
# Format code (required before commits)
cargo fmt

# Check formatting without changes
cargo fmt --check

# Run clippy linting (takes 15-20 seconds)
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

### Development Workflow with Nix Flake

This project uses a Nix flake for reproducible development environments:

```bash
# Enter the development shell
nix develop

# Or run commands directly:
nix develop --command cargo build --workspace --all-features
nix develop --command cargo test --workspace
nix develop --command cargo clippy --workspace --all-targets --all-features -- -D warnings
nix develop --command treefmt --fail-on-change  # Format all files
```

**If Nix is NOT available:** Use standard cargo commands directly (as shown above).

## Validation Scenarios

### Always Test These Scenarios After Making Changes:

1. **Build validation**: Ensure both debug and release builds succeed
2. **Basic functionality**: Test the CLI with example CUE files
3. **Error handling**: Test with invalid inputs to verify error messages

```bash
# Test basic CLI functionality
cargo run -- version
cargo run -- env print --path examples/env-basic --package examples

# Test JSON output format
cargo run -- env print --path examples/env-basic --package examples --output json

# Test error handling with invalid path
cargo run -- env print --path /nonexistent
```

Expected outputs:

- Version command shows version info with correlation ID
- env print shows environment variables in KEY=VALUE format
- JSON format outputs valid JSON structure
- Invalid path shows helpful error message with exit code 3

## Timing Expectations and Timeouts

**CRITICAL: NEVER CANCEL long-running operations. Always use appropriate timeouts:**

| Operation                 | Expected Time | Minimum Timeout |
| ------------------------- | ------------- | --------------- |
| `cargo build --workspace` | 90 seconds    | 180 seconds     |
| `cargo build --release`   | 45 seconds    | 120 seconds     |
| `cargo test --workspace`  | 50 seconds    | 120 seconds     |
| `cargo clippy`            | 18 seconds    | 60 seconds      |
| `cargo bench`             | 60+ seconds   | 300 seconds     |

### Build Process Details

- **Debug build**: Downloads dependencies first (~30s), then compiles (~60s)
- **Release build**: Longer optimization phase, but fewer total dependencies
- **Tests**: Runs unit and integration tests across all workspace crates (including pure-Rust `rscue` CUE evaluation tests in `cuenv-core`)

## Repository Structure

```
cuenv/
├── crates/
│   ├── core/              # Shared types, errors, validation, and pure-Rust CUE evaluation (rscue)
│   │   └── src/cue/       # CUE evaluation engine, loader, metadata, and export
│   ├── manifest/          # Schema DTO types (Project, Env, Tasks, CI, lockfile)
│   ├── task-exec/         # Task execution engine and caching
│   └── cuenv/             # CLI interface with TUI support
├── examples/
│   └── env-basic/         # Example CUE configuration files
├── .github/workflows/     # CI/CD configuration
└── flake.nix             # Nix flake configuration
```

## Common Tasks

### Working with CUE Files

cuenv evaluates CUE configuration files to extract environment variables:

```bash
# List what's in the examples directory
ls examples/env-basic/

# View example CUE file
cat examples/env-basic/env.cue

# Test with the example
cargo run -- env print --path examples/env-basic --package examples
```

### Testing Changes to Core Engine

```bash
# Test the core crate including the pure-Rust CUE engine
cargo test -p cuenv-core

# Run integration tests
cargo test -p cuenv-core --test integration_tests

# Test CUE evaluation edge cases
cargo test -p cuenv-core --test ffi_edge_cases
```

### Performance Testing

```bash
# Run benchmarks (NEVER CANCEL - takes 60+ seconds)
cargo bench --workspace --no-fail-fast
```

## CI/CD Integration

The project uses GitHub Actions with these key jobs:

- **lint-and-format**: treefmt and clippy checks
- **test-suite**: Tests on Ubuntu + macOS with Rust stable + MSRV (1.100.0)
- **supply-chain-security**: cargo-audit and cargo-deny checks
- **coverage**: Code coverage with cargo-llvm-cov
- **benchmarks**: Performance regression testing

### Always run before committing:

```bash
cargo fmt
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

## Troubleshooting

### Common Issues:

1. **Nix not available**: Use standard cargo commands instead
2. **cargo-audit/cargo-deny not found**: These are CI-only tools, skip locally
3. **Build appears frozen**: Builds can take 90+ seconds, especially first run

### Build Failures:

- Check Rust edition compatibility (requires 2024 edition, MSRV 1.100.0)
- Clear target directory: `rm -rf target/` and rebuild

### CUE Evaluation Engine:

Pure-Rust CUE evaluation lives in `crates/core/src/cue/` and is powered by `rscue`:

- Uses `rscue-core`, `rscue-parser`, `rscue-hir`, `rscue-loader`, `rscue-evaluator`, `rscue-export`, and `rscue-stdlib`
- Runs evaluations with a bounded worker thread and timeout (`CUENV_EVAL_TIMEOUT`, default 60s)
- No Go toolchain or CGO is required

## Key Files to Monitor

When making changes, always check these files:

- `Cargo.toml` (workspace configuration)
- `crates/core/src/cue/mod.rs` (CUE evaluation engine public API)
- `crates/core/src/cue/engine.rs` (pure-Rust `rscue` CUE evaluation implementation)
- `examples/env-basic/env.cue` (test CUE configuration)

## Security and Dependencies

The project uses cargo-deny for dependency checking:

- AGPL-3.0-or-later license (same as project)
- Allows MIT, Apache-2.0, BSD licenses
- Monitors security advisories
- Run `cargo audit` if available for vulnerability scanning

---

**Remember: This is an alpha-stage project focused on CUE evaluation and environment management. The CLI interface is in active development, but the core evaluation engine is production-ready.**
