//! Command-line entrypoint for the `rscue` CUE evaluator.

// Evaluation is allocation-heavy (vertex arenas, frozen value DAGs); mimalloc is
// substantially faster than the system allocator for this workload.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    std::process::exit(rscue_cli::run());
}
