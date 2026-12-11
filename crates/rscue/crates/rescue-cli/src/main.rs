//! Command-line entrypoint for the `rescue` CUE evaluator.

fn main() {
    std::process::exit(rescue_cli::run());
}
