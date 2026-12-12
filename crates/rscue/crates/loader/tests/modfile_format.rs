//! `ModuleFile::format` against files Go `cue` v0.18.0 formatted.
//!
//! Each `fixtures/modfile_format/<name>.input.cue` was written by hand or by a random generator;
//! its `<name>.golden.cue` is what `cue mod edit` (which parses and reformats) turned it into.

use std::path::Path;

use rscue_loader::{CueModFileParser, ModFileParser};

#[test]
fn format_matches_go_cue() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/modfile_format");
    let mut inputs: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".input.cue"))
        .collect();
    inputs.sort();
    assert!(inputs.len() > 100, "fixtures missing: {}", inputs.len());

    let mut failures = Vec::new();
    for input in &inputs {
        let name = input
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".input.cue", "");
        let golden = std::fs::read_to_string(dir.join(format!("{name}.golden.cue"))).unwrap();
        let source = std::fs::read_to_string(input).unwrap();
        let formatted = match CueModFileParser.parse_mod_file(input, &source) {
            Ok(file) => file.format(),
            Err(e) => format!("parse error: {e}"),
        };
        if formatted != golden {
            failures.push(format!("{name}:\n--- want\n{golden}--- got\n{formatted}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} files differ; first:\n{}",
        failures.len(),
        inputs.len(),
        failures[0]
    );
}
