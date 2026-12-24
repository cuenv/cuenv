//! Closedness differential tests.
//!
//! `testdata/closedness/cases.txtar` holds the cases and `expected.jsonl` what stock CUE
//! v0.18.0 makes of each one: rejected, or accepted with this JSON. `scripts/closedness_corpus.py`
//! writes both and re-checks them against a `cue` executable, so these tests need no `cue`.
#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_export::export_json;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Cases where rscue is documented to differ from stock CUE (see `AGENTS.md`, "Known
/// closedness gap"). The test fails when one starts to agree, so the entry gets removed
/// together with the fix.
const KNOWN_GAPS: &[&str] = &[
    "gap_combined_definitions",
    "gap_embedded_def_in_struct",
    "gap_embedded_def_via_def",
    "gap_embedded_def_literal",
    // `#W: close(#P)` inside a definition keeps the nested structs closed (issue 945).
    "closedef_inline_def_wrap",
    "closedef_deep_def_wrap",
];

/// Whether `name` is a case where rscue differs from stock CUE for a reason other than closedness.
/// The test fails when one starts to agree.
fn is_known_gap(name: &str) -> bool {
    // A disjunction of scalars embedded in a struct conflicts with the struct (issue 941).
    KNOWN_GAPS.contains(&name) || name.starts_with("scalar_default_")
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Reject,
    Accept(Value),
}

fn testdata(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/testdata/closedness")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn cases() -> Vec<(String, String)> {
    let text = testdata("cases.txtar");
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(name) = line
            .strip_prefix("-- ")
            .and_then(|l| l.trim_end().strip_suffix(" --"))
        {
            out.push((name.to_owned(), String::new()));
        } else if let Some((_, source)) = out.last_mut() {
            source.push_str(line);
        }
    }
    out
}

/// One stock CUE result per line: `{"case": name, "outcome": "accept" | "reject", "value": ..}`.
fn expected() -> BTreeMap<String, Value> {
    testdata("expected.jsonl")
        .lines()
        .map(|line| {
            let mut entry: Value = serde_json::from_str(line).expect("expected.jsonl line is JSON");
            let name = entry["case"].as_str().expect("case name").to_owned();
            entry.as_object_mut().expect("object").remove("case");
            (name, entry)
        })
        .collect()
}

fn rscue_outcome(source: &str) -> Outcome {
    let options = EvalOptions::default().with_language_version("v0.18.0");
    let Ok(out) = CueEvaluator::new().eval_source(source, &options) else {
        return Outcome::Reject;
    };
    match export_json(&out.value) {
        Ok(json) => Outcome::Accept(serde_json::from_str(&json).expect("rscue exports JSON")),
        Err(_) => Outcome::Reject,
    }
}

fn stock_outcome(entry: &Value) -> Outcome {
    match entry["outcome"].as_str() {
        Some("reject") => Outcome::Reject,
        Some("accept") => Outcome::Accept(entry["value"].clone()),
        other => panic!("unknown outcome {other:?}"),
    }
}

#[test]
fn corpus_and_expectations_cover_the_same_cases() {
    let names: Vec<String> = cases().into_iter().map(|(name, _)| name).collect();
    let expected = expected();
    assert!(names.len() > 900, "corpus shrank to {} cases", names.len());
    assert_eq!(names.len(), expected.len());
    for name in &names {
        assert!(expected.contains_key(name), "{name} has no expectation");
    }
    for gap in KNOWN_GAPS {
        assert!(expected.contains_key(*gap), "unknown gap {gap}");
    }
}

#[test]
fn rscue_agrees_with_stock_cue_on_closedness() {
    let expected = expected();
    let mut disagreements = Vec::new();
    for (name, source) in cases() {
        if is_known_gap(&name) {
            continue;
        }
        let want = stock_outcome(&expected[&name]);
        let got = rscue_outcome(&source);
        if got != want {
            disagreements.push(format!("{name}: stock cue {want:?}, rscue {got:?}"));
        }
    }
    assert!(
        disagreements.is_empty(),
        "{} case(s) differ from stock cue:\n{}",
        disagreements.len(),
        disagreements.join("\n")
    );
}

#[test]
fn known_closedness_gaps_still_differ() {
    let expected = expected();
    for (name, source) in cases() {
        if !is_known_gap(&name) {
            continue;
        }
        let want = stock_outcome(&expected[&name]);
        assert_ne!(
            rscue_outcome(&source),
            want,
            "{name} now agrees with stock cue: remove it from the known gaps (and from AGENTS.md)"
        );
    }
}
