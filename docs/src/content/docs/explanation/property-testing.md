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
