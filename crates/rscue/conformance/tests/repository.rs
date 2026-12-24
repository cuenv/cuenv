//! Differential check of rscue against stock CUE on this repository's own
//! configuration: the schema-compat fixtures and every example.
//!
//! Unlike the sweeps over external trees, nothing here is optional: the inputs
//! live in the checkout, so a missing fixture directory, a missing oracle, a
//! case the oracle itself fails, or a shrunken selection fails the test. The
//! one switch is `CUENV_CONFORMANCE_REQUIRED`: without it a missing `cue`
//! binary skips the test with a notice, so `cargo test` works on a machine
//! with no CUE installed; the CI check sets it, and then a missing binary is
//! an error.
#![expect(
    clippy::print_stderr,
    clippy::expect_used,
    clippy::panic,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_conformance::oracle::DiffOracleCompareOutcomesArgs;
use rscue_conformance::runner::TestCaseInputDiskArgs;
use rscue_conformance::{
    CueCommand, DiffOracle, GoCueOracle, RscueEvalRunner, TestCaseInput, TestCaseRunner,
};
use std::path::{Path, PathBuf};

/// Smallest selections the checkout must provide. A directory that lost most of
/// its cases fails instead of passing on what is left.
const MIN_ACCEPT: usize = 10;
const MIN_REJECT: usize = 30;
const MIN_EXAMPLES: usize = 30;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("the repository root exists")
}

/// The oracle, or `None` when `cue` cannot run and the check is not required.
fn oracle() -> Option<GoCueOracle> {
    let oracle = GoCueOracle::discover();
    // `bin_path` may be a bare `cue` that is found on PATH, so run it.
    let runs = std::process::Command::new(oracle.bin_path())
        .arg("version")
        .output()
        .is_ok_and(|output| output.status.success());
    if runs {
        return Some(oracle);
    }
    assert!(
        std::env::var_os("CUENV_CONFORMANCE_REQUIRED").is_none(),
        "CUENV_CONFORMANCE_REQUIRED is set, but `{}` does not run; set CUE_BIN to a CUE binary",
        oracle.bin_path().display()
    );
    eprintln!("SKIPPED: no runnable cue binary (set CUE_BIN or CUENV_CONFORMANCE_REQUIRED)");
    None
}

/// The directories of `parent` that hold CUE files, as `./`-relative targets.
fn directories(root: &Path, parent: &str) -> Vec<String> {
    let dir = root.join(parent);
    let mut found: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{} cannot be read: {e}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| {
            path.is_dir()
                && std::fs::read_dir(path).is_ok_and(|mut files| {
                    files.any(|file| {
                        // `.rules.cue` and other dot files are not part of the
                        // package: plain CUE skips them.
                        file.is_ok_and(|file| {
                            file.path().extension().and_then(|ext| ext.to_str()) == Some("cue")
                                && !file.file_name().to_string_lossy().starts_with('.')
                        })
                    })
                })
        })
        .map(|path| {
            format!(
                "./{parent}/{}",
                path.file_name().expect("file name").to_string_lossy()
            )
        })
        .collect();
    found.sort();
    found
}

/// The repository checkout, the stock CUE oracle and rscue's evaluator.
struct Fixtures {
    root: PathBuf,
    oracle: GoCueOracle,
    runner: RscueEvalRunner,
}

impl Fixtures {
    fn new(oracle: GoCueOracle) -> Self {
        Self {
            root: repository(),
            oracle,
            runner: RscueEvalRunner::new(),
        }
    }

    fn case(&self, id: &str, target: &str, command: CueCommand) -> TestCaseInput {
        TestCaseInput::disk(TestCaseInputDiskArgs {
            id: id.to_string(),
            work_dir: self.root.clone(),
            target: target.to_string(),
            command,
        })
    }

    /// Both tools export the same value, and both succeed: an accepted case
    /// that the oracle itself fails proves nothing.
    fn assert_same_export(&self, target: &str) {
        let case = self.case(&format!("accept:{target}"), target, CueCommand::ExportJson);
        let candidate = self.runner.run_case(&case).expect("rscue ran");
        let reference = self.oracle.run_reference(&case).expect("cue ran");
        assert!(
            reference.passed && !reference.skipped,
            "stock CUE does not export {target}: {:?} {}",
            reference.failure_reason,
            reference.stderr
        );
        assert!(
            candidate.passed,
            "rscue does not export {target}: {:?} {}",
            candidate.failure_reason, candidate.stderr
        );
        let diff = self.oracle.compare_outcomes(DiffOracleCompareOutcomesArgs {
            case_id: &case.id,
            command: case.command,
            candidate: &candidate,
            reference: &reference,
        });
        assert!(diff.matches, "{target}: {:?}", diff.diff_summary);
    }

    /// Both tools reject the fixture.
    fn assert_both_reject(&self, target: &str) {
        let case = self.case(&format!("reject:{target}"), target, CueCommand::Vet);
        let reference = self.oracle.run_reference(&case).expect("cue ran");
        assert!(
            !reference.passed && !reference.skipped,
            "stock CUE accepts the reject fixture {target}"
        );
        let candidate = self.runner.run_case(&case).expect("rscue ran");
        assert!(
            !candidate.passed,
            "rscue accepts the reject fixture {target}"
        );
    }
}

#[test]
fn schema_compat_fixtures_match_stock_cue() {
    let Some(oracle) = oracle() else { return };
    let fixtures = Fixtures::new(oracle);
    let base = "tests/schema-compat/testdata";

    let mut accepted = directories(&fixtures.root, &format!("{base}/accept"));
    accepted.extend(directories(&fixtures.root, &format!("{base}/stable")));
    assert!(
        accepted.len() >= MIN_ACCEPT,
        "only {} accept fixtures found, expected at least {MIN_ACCEPT}",
        accepted.len()
    );
    for target in &accepted {
        fixtures.assert_same_export(target);
    }

    let rejected = directories(&fixtures.root, &format!("{base}/reject"));
    assert!(
        rejected.len() >= MIN_REJECT,
        "only {} reject fixtures found, expected at least {MIN_REJECT}",
        rejected.len()
    );
    for target in &rejected {
        fixtures.assert_both_reject(target);
    }
    eprintln!(
        "schema-compat: {} accept, {} reject fixtures agree with stock CUE",
        accepted.len(),
        rejected.len()
    );
}

#[test]
fn every_example_exports_the_same_as_stock_cue() {
    let Some(oracle) = oracle() else { return };
    let fixtures = Fixtures::new(oracle);
    let root = &fixtures.root;

    let examples: Vec<String> = directories(root, "examples")
        .into_iter()
        // A project with `scriptDirs` needs a generated, uncommitted file that
        // `cuenv sync` writes; `scripts/check-schema-compat.sh` covers those.
        .filter(|target| !root.join(target).join("scripts.gen.cue").exists())
        .filter(|target| !project_uses_script_dirs(&root.join(target)))
        .collect();
    assert!(
        examples.len() >= MIN_EXAMPLES,
        "only {} examples found, expected at least {MIN_EXAMPLES}",
        examples.len()
    );
    for target in &examples {
        fixtures.assert_same_export(target);
    }
    eprintln!("examples: {} agree with stock CUE", examples.len());
}

fn project_uses_script_dirs(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|files| {
        files
            .flatten()
            .filter(|file| file.path().extension().and_then(|ext| ext.to_str()) == Some("cue"))
            .any(|file| {
                std::fs::read_to_string(file.path()).is_ok_and(|text| text.contains("scriptDirs"))
            })
    })
}
