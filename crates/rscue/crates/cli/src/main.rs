//! Command-line entrypoint for the `rscue` CUE evaluator.

fn main() {
    std::process::exit(rscue_cli::run());
}
