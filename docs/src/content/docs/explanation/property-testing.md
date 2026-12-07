---
title: Property tests and fuzzing
description: Which invariants cuenv checks with generated inputs, and how to run them
---

cuenv checks the code that handles untrusted or security-sensitive input with
generated inputs as well as hand-written cases. Property tests use
[`proptest`](https://docs.rs/proptest) and run with the normal test suite, so
they cost nothing at runtime: they are test-only dependencies and never reach a
release binary.

## What is covered

| Crate | File | Invariant |
| --- | --- | --- |
| `cuenv-task-graph` | `tests/proptest_graph_tests.rs` | Topological order respects every dependency, parallel groups are independent, cycle detection is exact, results are deterministic. |
| `cuenv-events` | `tests/redaction_properties.rs` | A registered secret never survives redaction wherever it sits, including overlapping secrets, each line of a multi-line secret, and the debug-quoted and JSON-quoted forms. Redaction is idempotent. |
| `cuenv-manifest` | `tests/lockfile_properties.rs` | `Lockfile::load` never panics on arbitrary or truncated input, what `save` writes loads back equal, and a VCS path into git or cuenv internals is refused in any letter case. |

## Running them

```bash
cargo test -p cuenv-events --test redaction_properties
cargo test -p cuenv-manifest --test lockfile_properties
cargo test -p cuenv-task-graph --test proptest_graph_tests
```

A failing property prints a minimal counterexample. Proptest also records it in
a `proptest-regressions/` file next to the test; commit that file so the case
is replayed on every run.

More properties live beside the code they cover:

| Crate | File | Invariant |
| --- | --- | --- |
| `cuenv-ci` | `tests/ir_validation_properties.rs` | IR cycle detection agrees with an independent oracle on arbitrary graphs, backward-only graphs always validate, a missing dependency is always reported, and the IR survives a JSON round trip. |
| `cuenv-infrastructure` | `tests/object_key_properties.rs` | A bucket key that parses is the canonical spelling of the tenant it names, keys built for a tenant parse back to it, and no input panics the key or S3 XML parsers. |
| `cuenv-infrastructure` | `tests/user_json_properties.rs` | Resource state and identity JSON reads back unchanged through a state document whatever its keys, including objects keyed like `serde_json` internals; a decimal is read exactly or refused, never rounded; no text panics the reader. A unit test in `src/lossless_json.rs` checks the reader accepts what `serde_json` accepts. |
| `cuenv-services` | `tests/duration_properties.rs` | Duration parsing never panics, whole units are exact and compound durations sum. |

## Fuzzing

Property tests run a few hundred generated cases on every pull request.
Coverage-guided fuzzing explores much deeper but needs a nightly toolchain, so
it lives in `tools/fuzz/`, a workspace of its own that the root workspace never
builds. The targets are:

| Target | What must hold |
| --- | --- |
| `lockfile_load` | Any bytes load or are refused without a panic; what loads saves and loads back equal. |
| `redaction` | No registered secret survives redaction of any text. |
| `object_store_parsers` | The object-store key grammar and S3 XML parsers never panic, and a parsed key is canonical. |
| `user_json` | State and provider JSON, including objects keyed like `serde_json` internals, reads without a panic, never rounds a number, and reads back unchanged. |
| `duration` | Duration parsing never panics. |

Run one locally:

```bash
cargo install cargo-fuzz --locked
cargo +nightly fuzz run --fuzz-dir tools/fuzz lockfile_load -- -max_total_time=60
```

The `fuzz` pipeline (`cuenv-fuzz.yml`) runs every target nightly and on demand:
`gh workflow run cuenv-fuzz.yml --ref <branch>`. It never runs on pull requests,
so the hot path and the PR gate are unaffected. A crash prints the failing input;
reproduce it with `cargo +nightly fuzz run --fuzz-dir tools/fuzz <target> <artifact>`, turn it into a
regression test beside the code, and fix the root cause.
