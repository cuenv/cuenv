//! Tests for the in-process CUE publisher, against rscue's mock registry.

use super::*;
use rscue_loader::testing::MockRegistry;
use std::collections::BTreeMap;
use std::fs;

const MODULE_FILE_TEXT: &str =
    "module: \"example.com/m\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"git\"\n";

/// Commits `files` in a new repository at `root`.
fn commit(root: &Path, files: &BTreeMap<&str, &str>) {
    let mut repo = gix::init(root).unwrap();
    {
        let mut config = repo.config_snapshot_mut();
        config.set_raw_value("user.name", "Test").unwrap();
        config.set_raw_value("user.email", "t@example.com").unwrap();
    }
    let mut editor = repo.edit_tree(repo.empty_tree().id).unwrap();
    for (path, data) in files {
        let blob = repo.write_blob(data.as_bytes()).unwrap();
        editor
            .upsert(*path, gix::object::tree::EntryKind::Blob, blob)
            .unwrap();
    }
    let tree = editor.write().unwrap().detach();
    repo.commit("HEAD", "source", tree, None::<gix::ObjectId>)
        .unwrap();
}

fn module(module_file: &'static str) -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("cue.mod/module.cue", module_file),
        ("schema/a.cue", "package schema\nA: 1\n"),
        ("root.cue", "package m\nB: 2\n"),
    ])
}

/// Where and how a test publishes.
#[derive(Clone, Copy)]
struct Via<'a> {
    dry_run: cuenv_core::DryRun,
    registry: &'a RscueRegistryConfig,
}

fn run(root: &Path, version: &str, via: Via<'_>) -> Result<Published> {
    let scratch = tempfile::tempdir().unwrap();
    publish(&RscuePublish {
        root,
        scratch: scratch.path(),
        version,
        dry_run: via.dry_run,
        registry: via.registry,
        expected_module: None,
    })
}

fn mock_config(registry: &MockRegistry) -> RscueRegistryConfig {
    RscueRegistryConfig::parse(&registry.host()).unwrap()
}

#[test]
fn a_dry_run_lists_the_committed_files_and_leaves_the_registry_alone() {
    let temp = tempfile::tempdir().unwrap();
    commit(temp.path(), &module(MODULE_FILE_TEXT));
    fs::write(temp.path().join("untracked.cue"), "package m\n").unwrap();
    let registry = MockRegistry::start();

    let published = run(
        temp.path(),
        "v1.2.3",
        Via {
            dry_run: cuenv_core::DryRun::Yes,
            registry: &mock_config(&registry),
        },
    );
    // example.com/m has no major suffix, so v1.2.3 is refused, not v0.
    assert!(published.is_err());

    let published = run(
        temp.path(),
        "v0.1.2",
        Via {
            dry_run: cuenv_core::DryRun::Yes,
            registry: &mock_config(&registry),
        },
    )
    .unwrap();
    let mut files = published.files;
    files.sort();
    assert_eq!(files, ["cue.mod/module.cue", "root.cue", "schema/a.cue"]);
    assert!(registry.requests().is_empty(), "{:?}", registry.requests());
}

#[test]
fn a_publish_pushes_the_module_with_the_commit_it_came_from() {
    let temp = tempfile::tempdir().unwrap();
    commit(temp.path(), &module(MODULE_FILE_TEXT));
    let commit_id = gix::open(temp.path())
        .unwrap()
        .head_id()
        .unwrap()
        .to_string();
    let registry = MockRegistry::start();

    let published = run(
        temp.path(),
        "v0.1.2",
        Via {
            dry_run: cuenv_core::DryRun::No,
            registry: &mock_config(&registry),
        },
    )
    .unwrap();
    assert_eq!(published.files.len(), 3);

    let manifest = registry
        .manifest_bytes("example.com/m", "v0.1.2")
        .expect("the manifest was pushed");
    let manifest = String::from_utf8(manifest).unwrap();
    assert!(manifest.contains(&commit_id), "{manifest}");
    assert!(manifest.contains("org.cuelang.vcs-type"), "{manifest}");
}

#[test]
fn a_version_of_another_major_than_the_module_is_refused_with_the_fix() {
    let temp = tempfile::tempdir().unwrap();
    commit(temp.path(), &module(MODULE_FILE_TEXT));
    let registry = MockRegistry::start();
    let error = run(
        temp.path(),
        "v1.0.0",
        Via {
            dry_run: cuenv_core::DryRun::Yes,
            registry: &mock_config(&registry),
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("major version"), "{error}");
    assert!(error.contains("@v1"), "{error}");
}

#[test]
fn a_module_that_declares_its_major_publishes_that_major() {
    let temp = tempfile::tempdir().unwrap();
    commit(
        temp.path(),
        &module(
            "module: \"example.com/m@v1\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"git\"\n",
        ),
    );
    let registry = MockRegistry::start();
    let config = mock_config(&registry);
    let via = Via {
        dry_run: cuenv_core::DryRun::No,
        registry: &config,
    };

    assert!(run(temp.path(), "v1.0.0", via).is_ok());
    assert!(registry.manifest_bytes("example.com/m", "v1.0.0").is_some());
    let error = run(temp.path(), "v0.9.0", via).unwrap_err().to_string();
    assert!(error.contains("major version `v1`"), "{error}");
}

#[test]
fn a_module_without_a_source_field_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    commit(
        temp.path(),
        &module("module: \"example.com/m\"\nlanguage: version: \"v0.18.0\"\n"),
    );
    let registry = MockRegistry::start();
    let error = run(
        temp.path(),
        "v0.1.2",
        Via {
            dry_run: cuenv_core::DryRun::Yes,
            registry: &mock_config(&registry),
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("source"), "{error}");
}

#[test]
fn an_unreachable_registry_fails_the_publish_but_not_the_dry_run() {
    let temp = tempfile::tempdir().unwrap();
    commit(temp.path(), &module(MODULE_FILE_TEXT));
    let config = RscueRegistryConfig::parse("127.0.0.1:1+insecure").unwrap();
    assert!(
        run(
            temp.path(),
            "v0.1.2",
            Via {
                dry_run: cuenv_core::DryRun::Yes,
                registry: &config
            }
        )
        .is_ok()
    );
    assert!(
        run(
            temp.path(),
            "v0.1.2",
            Via {
                dry_run: cuenv_core::DryRun::No,
                registry: &config
            }
        )
        .is_err()
    );
}

#[test]
fn a_publish_reports_the_files_of_the_archive_not_of_the_commit() {
    // A tracked file of a nested module stays out of the archive, as with
    // `cue mod publish`: the count a publish prints must be the archive's.
    let mut files = module(MODULE_FILE_TEXT);
    files.insert("nested/cue.mod/module.cue", "module: \"example.com/n\"\n");
    files.insert("nested/n.cue", "package n\nC: 3\n");
    let temp = tempfile::tempdir().unwrap();
    commit(temp.path(), &files);
    let registry = MockRegistry::start();
    let config = mock_config(&registry);

    let mut dry = run(
        temp.path(),
        "v0.1.2",
        Via {
            dry_run: cuenv_core::DryRun::Yes,
            registry: &config,
        },
    )
    .unwrap()
    .files;
    let mut pushed = run(
        temp.path(),
        "v0.1.2",
        Via {
            dry_run: cuenv_core::DryRun::No,
            registry: &config,
        },
    )
    .unwrap()
    .files;
    dry.sort();
    pushed.sort();

    assert_eq!(dry, ["cue.mod/module.cue", "root.cue", "schema/a.cue"]);
    assert_eq!(pushed, dry);
    assert!(registry.manifest_bytes("example.com/m", "v0.1.2").is_some());
}
