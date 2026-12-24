//! Publishing bare binaries from a directory of prebuilt ones.

use super::{OrchestratorConfig, ReleaseOrchestrator};
use crate::artifact::Target;
use crate::portable::tests::{binary_for, elf};
use proptest::prelude::*;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

const ALL: [Target; 3] = [Target::LinuxX64, Target::LinuxArm64, Target::DarwinArm64];

fn orchestrator(dir: &Path) -> ReleaseOrchestrator {
    ReleaseOrchestrator::new(
        OrchestratorConfig::new("cuenv", "1.2.3")
            .with_targets(ALL.to_vec())
            .with_output_dir(dir.join("out"))
            .with_prebuilt_dir(dir),
    )
}

fn place(dir: &Path, target: Target, bytes: &[u8]) {
    let folder = dir.join(target.short_id());
    fs::create_dir_all(&folder).expect("create target directory");
    fs::write(folder.join("cuenv"), bytes).expect("write binary");
}

#[test]
fn each_prebuilt_binary_is_published_as_binary_dash_target() {
    let dist = TempDir::new().expect("tempdir");
    let binary = binary_for(Target::LinuxX64);
    place(dist.path(), Target::LinuxX64, &binary);
    place(
        dist.path(),
        Target::DarwinArm64,
        &binary_for(Target::DarwinArm64),
    );

    let artifacts = orchestrator(dist.path())
        .load_existing_artifacts()
        .expect("load");

    let names: Vec<&str> = artifacts.iter().map(|a| a.archive_name.as_str()).collect();
    assert_eq!(names, ["cuenv-linux-x64", "cuenv-darwin-arm64"]);
    assert_eq!(artifacts[0].sha256, hex::encode(Sha256::digest(&binary)));
    assert_eq!(
        artifacts[0].archive_path,
        dist.path().join("linux-x64").join("cuenv")
    );
}

#[test]
fn each_prebuilt_binary_gets_a_checksum_file_sha256sum_can_check() {
    let dist = TempDir::new().expect("tempdir");
    let binary = binary_for(Target::LinuxArm64);
    place(dist.path(), Target::LinuxArm64, &binary);

    let artifacts = orchestrator(dist.path())
        .load_existing_artifacts()
        .expect("load");

    assert_eq!(
        artifacts[0].checksum_path,
        dist.path().join("out").join("cuenv-linux-arm64.sha256")
    );
    assert_eq!(
        fs::read_to_string(&artifacts[0].checksum_path).expect("checksum file"),
        format!(
            "{}  cuenv-linux-arm64\n",
            hex::encode(Sha256::digest(&binary))
        )
    );
}

#[test]
fn a_dry_run_writes_the_checksum_files_too_so_it_can_list_them() {
    let dist = TempDir::new().expect("tempdir");
    place(dist.path(), Target::LinuxX64, &elf(None, &[], None));
    let orchestrator = ReleaseOrchestrator::new(
        OrchestratorConfig::new("cuenv", "1.2.3")
            .with_targets(ALL.to_vec())
            .with_output_dir(dist.path().join("out"))
            .with_prebuilt_dir(dist.path())
            .with_dry_run(cuenv_core::DryRun::Yes),
    );

    let artifacts = orchestrator.load_existing_artifacts().expect("load");

    assert!(artifacts[0].checksum_path.is_file());
    assert!(
        !dist
            .path()
            .join("linux-x64")
            .join("cuenv-linux-x64.sha256")
            .exists()
    );
}

#[test]
fn a_binary_that_only_runs_where_it_was_built_is_never_published() {
    let dist = TempDir::new().expect("tempdir");
    let tied = elf(
        Some("/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-glibc-2.40/lib/ld-linux-x86-64.so.2"),
        &[],
        None,
    );
    place(dist.path(), Target::LinuxX64, &tied);

    let error = orchestrator(dist.path())
        .load_existing_artifacts()
        .expect_err("a store-linked binary must be refused");

    assert!(error.to_string().contains("not portable"), "{error}");
}

#[test]
fn a_binary_filed_under_another_platform_is_never_published() {
    let dist = TempDir::new().expect("tempdir");
    // One Linux x86-64 executable copied into every platform's directory.
    let linux = binary_for(Target::LinuxX64);
    for target in ALL {
        place(dist.path(), target, &linux);
    }

    let error = orchestrator(dist.path())
        .load_existing_artifacts()
        .expect_err("a binary under the wrong platform must be refused");

    let text = error.to_string();
    assert!(text.contains("linux-arm64 binary"), "{error}");
}

proptest! {
    /// Whichever targets have a binary, exactly those are published, in the
    /// configured order, each named for its target and checksummed from its
    /// own bytes.
    #[test]
    fn exactly_the_present_targets_are_published(
        present in proptest::collection::vec(any::<bool>(), 3),
        salt in proptest::collection::vec(any::<u8>(), 0..8),
    ) {
        let dist = TempDir::new().expect("tempdir");
        let mut expected = Vec::new();
        for (target, here) in ALL.iter().zip(&present) {
            if *here {
                let mut binary = binary_for(*target);
                binary.extend_from_slice(&salt);
                binary.extend_from_slice(target.short_id().as_bytes());
                place(dist.path(), *target, &binary);
                expected.push((
                    format!("cuenv-{}", target.short_id()),
                    hex::encode(Sha256::digest(&binary)),
                ));
            }
        }

        let artifacts = orchestrator(dist.path())
            .load_existing_artifacts()
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        let got: Vec<(String, String)> = artifacts
            .into_iter()
            .map(|a| (a.archive_name, a.sha256))
            .collect();
        prop_assert_eq!(got, expected);
    }
}
