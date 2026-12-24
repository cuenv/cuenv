//! Tests for the CUE registry backend's checkout recreation.

use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::process::Command;

/// Commits `files` (path to content, with an executable flag) in a new
/// repository at `root`, plus one tracked symlink, and returns the tree id.
fn commit_source(root: &Path, files: &BTreeMap<String, (Vec<u8>, bool)>) -> gix::ObjectId {
    let mut repo = gix::init(root).unwrap();
    {
        let mut config = repo.config_snapshot_mut();
        config.set_raw_value("user.name", "Test").unwrap();
        config.set_raw_value("user.email", "t@example.com").unwrap();
    }
    let mut editor = repo.edit_tree(repo.empty_tree().id).unwrap();
    for (path, (data, executable)) in files {
        let kind = if *executable {
            EntryKind::BlobExecutable
        } else {
            EntryKind::Blob
        };
        let blob = repo.write_blob(data).unwrap();
        editor.upsert(path.as_str(), kind, blob).unwrap();
    }
    let link = repo.write_blob(b"cue.mod/module.cue").unwrap();
    editor.upsert("link", EntryKind::Link, link).unwrap();
    let tree = editor.write().unwrap().detach();
    repo.commit("HEAD", "source", tree, None::<gix::ObjectId>)
        .unwrap();
    tree
}

fn head_tree(root: &Path) -> gix::ObjectId {
    let repo = gix::open(root).unwrap();
    repo.head_commit().unwrap().tree_id().unwrap().detach()
}

fn sample() -> BTreeMap<String, (Vec<u8>, bool)> {
    BTreeMap::from([
        (
            "cue.mod/module.cue".to_string(),
            (b"module: \"example.com/m@v0\"\n".to_vec(), false),
        ),
        ("schema/a.cue".to_string(), (b"package a\n".to_vec(), false)),
        ("bin/run.sh".to_string(), (b"#!/bin/sh\n".to_vec(), true)),
    ])
}

#[test]
fn recreated_checkout_has_the_same_tree_and_a_clean_status() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let dest = temp.path().join("dest");
    fs::create_dir_all(&source).unwrap();
    let tree = commit_source(&source, &sample());

    // Untracked build output in the source must not travel.
    fs::write(source.join("target.bin"), b"noise").unwrap();

    let files = recreate_head(&source, &dest).unwrap();
    assert_eq!(files, 4);
    assert_eq!(head_tree(&dest), tree);
    assert!(!dest.join("target.bin").exists());
    assert_eq!(
        fs::read_link(dest.join("link")).unwrap(),
        Path::new("cue.mod/module.cue")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dest.join("bin/run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
    }

    // `cue` asks git whether the module is clean; so do we, when git exists.
    if let Ok(output) = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&dest)
        .output()
        && output.status.success()
    {
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    }
}

#[test]
fn a_directory_importing_generated_provider_types_stays_out_of_the_module() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let dest = temp.path().join("dest");
    fs::create_dir_all(&source).unwrap();
    let mut files = sample();
    files.insert(
        "infra/a/infrastructure.cue".to_string(),
        (
            b"package a\nimport x \"registry.terraform.io/cloudflare/cloudflare/resources/r\"\n"
                .to_vec(),
            false,
        ),
    );
    files.insert(
        "infra/a/env.cue".to_string(),
        (b"package a\n".to_vec(), false),
    );
    files.insert(
        "infra/a/sub/keep.cue".to_string(),
        (b"package sub\n".to_vec(), false),
    );
    files.insert(
        "infra/b/env.cue".to_string(),
        (b"package b\n".to_vec(), false),
    );
    commit_source(&source, &files);

    recreate_head(&source, &dest).unwrap();
    assert!(!dest.join("infra/a/infrastructure.cue").exists());
    assert!(!dest.join("infra/a/env.cue").exists());
    assert!(dest.join("infra/a/sub/keep.cue").exists());
    assert!(dest.join("infra/b/env.cue").exists());
    assert!(dest.join("schema/a.cue").exists());
}

#[test]
fn declared_module_reads_the_module_field() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("module.cue");
    fs::write(
        &file,
        "module: \"github.com/cuenv/cuenv@v0\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    assert_eq!(
        declared_module(&file).unwrap().module,
        "github.com/cuenv/cuenv@v0"
    );
    fs::write(&file, "language: version: \"v0.18.0\"\n").unwrap();
    assert!(declared_module(&file).is_err());
}

/// Every legal way to write the declaration reads as the same module, and a
/// `module` field somewhere else in the file is never mistaken for it.
#[test]
fn declared_module_is_the_top_level_declaration_whatever_the_layout() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("module.cue");
    let expected = "github.com/acme/app@v1";
    for text in [
        "module: \"github.com/acme/app@v1\"\nlanguage: version: \"v0.18.0\"\n",
        "module:\"github.com/acme/app@v1\"\n",
        "module: \"github.com/acme/app@v1\" // the module\n",
        "// header\nlanguage: version: \"v0.18.0\"\nmodule: \"github.com/acme/app@v1\"\n",
        "language: version: \"v0.18.0\"\n\nmodule: \"github.com/acme/app@v1\"\n",
        "language: {\n\tversion: \"v0.18.0\"\n}\nmodule: \"github.com/acme/app@v1\"\n",
        "module: \"github.com/acme/app@v1\"\ncustom: {\n\tother: {\n\t\tmodule: \"github.com/other/thing@v0\"\n\t}\n}\n",
        // Metadata above the declaration, with a `module` field of its own.
        "custom: {\n\tother: {\n\t\tmodule: \"github.com/other/thing@v0\"\n\t}\n}\nmodule: \"github.com/acme/app@v1\"\n",
        "custom: legacy: {\n  module: \"x/y@v0\"\n}\nmodule: \"github.com/acme/app@v1\"\n",
        "module: \"github.com/acme/\\u0061pp@v1\"\n",
    ] {
        let text = if text.contains("language") {
            text.to_string()
        } else {
            format!("language: version: \"v0.18.0\"\n{text}")
        };
        fs::write(&file, &text).unwrap();
        assert_eq!(declared_module(&file).unwrap().module, expected, "{text:?}");
    }
    // What is not a module declaration is not read as one.
    for text in [
        "language: version: \"v0.18.0\"\n",
        "language: version: \"v0.18.0\"\ncustom: other: module: \"github.com/other/thing@v0\"\n",
        "language: version: \"v0.18.0\"\nmodule: \"\"\n",
        "language: version: \"v0.18.0\"\nmodule: 3\n",
    ] {
        fs::write(&file, text).unwrap();
        assert!(declared_module(&file).is_err(), "{text:?}");
    }
}

#[test]
fn the_major_check_reads_the_same_declaration() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("cue.mod")).unwrap();
    fs::write(
        temp.path().join("cue.mod/module.cue"),
        "language: version: \"v0.18.0\"\ncustom: {\n\tother: {\n\t\tmodule: \"github.com/other/thing@v0\"\n\t}\n}\nmodule: \"github.com/acme/app@v1\"\n",
    )
    .unwrap();
    CueRegistryBackend::check_module_major(temp.path(), "1.2.3").unwrap();
    assert!(CueRegistryBackend::check_module_major(temp.path(), "0.9.0").is_err());
}

#[test]
fn module_versions_carry_one_v() {
    assert_eq!(CueRegistryBackend::module_version("0.86.0"), "v0.86.0");
    assert_eq!(CueRegistryBackend::module_version("v0.86.0"), "v0.86.0");
}

#[tokio::test]
async fn a_module_path_that_differs_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    commit_source(&source, &sample());
    fs::create_dir_all(source.join("cue.mod")).unwrap();
    fs::write(
        source.join("cue.mod/module.cue"),
        "module: \"example.com/m@v0\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    let backend = CueRegistryBackend::new(
        CueRegistryConfig::new(&source).with_module(Some("other.com/x".into())),
    );
    let ctx = BackendContext::new("m", "1.0.0");
    let error = backend.publish(&ctx, &[]).await.unwrap_err();
    assert!(error.to_string().contains("declares"), "{error}");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Whatever HEAD holds, the recreated checkout commits the identical tree.
    #[test]
    fn recreation_preserves_the_tree(
        files in proptest::collection::btree_map(
            "[a-z]{1,4}(/[a-z]{1,4}){0,2}\\.cue",
            (proptest::collection::vec(any::<u8>(), 0..64), any::<bool>()),
            1..8,
        )
    ) {
        // A path may not be both a file and a directory of another path.
        let paths: Vec<&String> = files.keys().collect();
        prop_assume!(paths.iter().all(|a| paths.iter().all(|b| a == b || !b.starts_with(&format!("{}/", a.trim_end_matches(".cue"))))));
        let names: std::collections::BTreeSet<_> = files.keys().map(|p| p.rsplit('/').next().unwrap().to_string()).collect();
        prop_assume!(!names.contains("link"));
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&source).unwrap();
        let tree = commit_source(&source, &files);
        recreate_head(&source, &dest).unwrap();
        prop_assert_eq!(head_tree(&dest), tree);
    }
}
