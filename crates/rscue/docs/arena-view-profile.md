# ArenaView allocation profile

This profile measures the cost of constructing borrowed evaluator views for composite values. It uses two in-process evaluations through `CueEvaluator::eval_source` with default options. The `json.Marshal` workload traverses every record. The `struct.MinFields` workload inspects the visible top-level fields and leaves nested contents for later demand.

## Baseline

Measurements use the workspace release profile on an AMD Ryzen 7 7840U with Rust 1.99.1. Counts include allocation and reallocation calls. KiB denotes bytes requested from the allocator, including reallocation requests.

| Workload | Records × items | View calls per evaluation | View allocations / total | View KiB / total | View CPU / total |
| --- | ---: | ---: | ---: | ---: | ---: |
| `json.Marshal` | 8 × 8 | 1 | 289 / 1,854 (15.6%) | 37.3 / 969.8 (3.8%) | 14.3 / 553.7 µs (2.6%) |
| `json.Marshal` | 32 × 32 | 1 | 4,225 / 23,648 (17.9%) | 567.8 / 16,238.2 (3.5%) | 521.9 / 8,231.9 µs (6.3%) |
| `struct.MinFields` | 8 × 8 | 1 | 25 / 2,506 (1.0%) | 2.4 / 1,024.9 (0.2%) | 4.3 / 530.7 µs (0.8%) |
| `struct.MinFields` | 32 × 32 | 1 | 97 / 33,136 (0.3%) | 9.8 / 17,029.6 (0.1%) | 12.9 / 6,673.9 µs (0.2%) |

The Marshal allocation count is consistent with one field-vector allocation per struct, one element-vector allocation per list and one string allocation per field label during view construction. MinFields creates the view while its nested fields are still being evaluated on demand.

## Reproducing the measurements

Apply the [instrumentation patch](arena-view-profile.patch) in a disposable Linux x86-64 checkout. The example generates the nested records before measuring. Its arguments select workload, record count, items per record, iterations and measurement mode.

```bash
repo=$(pwd)
scratch=$(mktemp -d)
git archive HEAD | tar -x -C "$scratch"
git -C "$scratch" apply "$repo/docs/arena-view-profile.patch"
cd "$scratch"
cargo +stable build --release --locked -p rscue-evaluator --example arena_view_profile
profile=target/release/examples/arena_view_profile

for workload in stdlib validator; do
    for size in 8 32; do
        "$profile" "$workload" "$size" "$size" 10 alloc
        for sample in 1 2 3; do
            "$profile" "$workload" "$size" "$size" 100 cpu
            "$profile" "$workload" "$size" "$size" 100 control
        done
    done
done
```

The CSV columns are workload, records, items, iterations, mode, total CPU ns, view CPU ns, view calls, total allocations, view allocations, total allocation bytes and view allocation bytes. Divide the counts and times by the iteration count. Report the median of the three CPU samples.

Each evaluation goes through the normal parse, lower, evaluate and drop phases. The intervals exclude fixture generation and three warm-up evaluations. The allocation pass counts `alloc`, `alloc_zeroed` and `realloc` through the system allocator. It uses a thread-local flag to include recursive work under outer composite view construction. The CPU pass disables allocator counting and measures view construction with the thread CPU clock and total evaluation with the process CPU clock. Later metadata copies during builtin traversal and destruction are outside the view timer.

## Cursor experiment

The larger Marshal case warranted trying a private borrowed cursor. The [prototype patch](arena-view-cursor.patch) borrows vertex values and field metadata from the arena. It allocates child cursors when a struct or list is traversed and creates owned field metadata when a caller requests it. It uses the same export ordering and delegates embedded scalars and constrained values to the eager view. Frozen evaluation output and validator dispatch use their existing paths.

Apply the cursor patch after the instrumentation patch, then rebuild in the scratch directory. The final argument selects the eager view or cursor in the same binary.

```bash
git apply "$repo/docs/arena-view-cursor.patch"
cargo +stable build --release --locked -p rscue-evaluator --example arena_view_profile
for size in 8 32; do
    "$profile" stdlib "$size" "$size" 10 alloc eager
    "$profile" stdlib "$size" "$size" 10 alloc cursor
    for pair in 1 2 3 4 5; do
        if ((pair % 2)); then variants=(eager cursor); else variants=(cursor eager); fi
        for variant in "${variants[@]}"; do
            "$profile" stdlib "$size" "$size" 100 control "$variant"
        done
    done
done
```

| Records × items | Allocations, eager → cursor | Requested KiB, eager → cursor | Median total CPU, eager → cursor |
| --- | ---: | ---: | ---: |
| 8 × 8 | 1,854 → 1,646 (−11.2%) | 969.8 → 951.1 (−1.9%) | 775.6 → 737.4 µs (−4.9%) |
| 32 × 32 | 23,648 → 20,512 (−13.3%) | 16,238.2 → 15,954.9 (−1.7%) | 7,613.5 → 7,735.4 µs (+1.6%) |

Both modes produced identical Marshal output on the generated workloads and on a closed struct covering field order, attributes, optional fields, definitions, hidden fields and a visible quoted label beginning with `_`. They produced the same diagnostic for the unresolved required-field fixture.

Keep the cursor experimental. It eliminated the initial copies of field labels on these inputs, but the requested-byte reductions were under 2% and the larger workload showed no CPU gain. The extra view implementation would need broad coverage of special CUE values and consumers beyond Marshal.
