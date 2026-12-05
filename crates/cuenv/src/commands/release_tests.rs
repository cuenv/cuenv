use super::{ChangesetDescription, OutputFormat};
use cuenv_release::{CargoManifest, TagType};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

/// Create a test directory with proper prefix (non-hidden) for gix compatibility.
///
/// gix has stricter checks on temp directories that start with `.` (hidden directories).
/// The default `TempDir::new()` creates hidden directories like `.tmpXXXXX`, which can
/// cause gix to fail with "does not appear to be a git repository".
fn create_test_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("cuenv_test_")
        .tempdir()
        .expect("Failed to create temp directory")
}

fn create_test_workspace(temp: &TempDir) -> String {
    let root = temp.path();

    // Create root Cargo.toml
    let root_manifest = r#"[workspace]
resolver = "2"
members = ["crates/foo", "crates/bar"]

[workspace.package]
version = "1.0.0"
edition = "2021"

[workspace.dependencies]
foo = { path = "crates/foo", version = "1.0.0" }
bar = { path = "crates/bar", version = "1.0.0" }
"#;
    fs::write(root.join("Cargo.toml"), root_manifest).unwrap();

    // Create member crates
    fs::create_dir_all(root.join("crates/foo")).unwrap();
    fs::create_dir_all(root.join("crates/bar")).unwrap();

    let foo_manifest = r#"[package]
name = "foo"
version.workspace = true
"#;
    fs::write(root.join("crates/foo/Cargo.toml"), foo_manifest).unwrap();

    let bar_manifest = r#"[package]
name = "bar"
version.workspace = true
"#;
    fs::write(root.join("crates/bar/Cargo.toml"), bar_manifest).unwrap();

    root.to_string_lossy().to_string()
}

#[test]
fn test_changeset_add() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().to_str().unwrap();

    let packages = vec![("my-pkg".to_string(), "minor".to_string())];

    let result = super::execute_changeset_add(
        path,
        &packages,
        ChangesetDescription {
            summary: Some("Add feature"),
            description: Some("Details here"),
        },
    );

    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.contains("Created changeset"));
    assert!(output.contains("Add feature"));
}

#[test]
fn test_changeset_add_invalid_bump() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().to_str().unwrap();

    let packages = vec![("my-pkg".to_string(), "invalid".to_string())];

    let result = super::execute_changeset_add(
        path,
        &packages,
        ChangesetDescription {
            summary: Some("Test"),
            description: None,
        },
    );
    assert!(result.is_err());
}

#[test]
fn test_changeset_add_no_packages() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().to_str().unwrap();

    let packages: Vec<(String, String)> = vec![];

    let result = super::execute_changeset_add(
        path,
        &packages,
        ChangesetDescription {
            summary: Some("Test"),
            description: None,
        },
    );
    assert!(result.is_err());
}

#[test]
fn test_changeset_status_empty() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().to_str().unwrap();

    let result = super::execute_changeset_status(path);
    assert!(result.is_ok());
    assert!(result.unwrap().contains("No pending changesets"));
}

#[test]
fn test_changeset_status_with_changesets() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().to_str().unwrap();

    // First add a changeset
    let packages = vec![("pkg-a".to_string(), "minor".to_string())];
    super::execute_changeset_add(
        path,
        &packages,
        ChangesetDescription {
            summary: Some("Add feature"),
            description: None,
        },
    )
    .unwrap();

    // Then check status
    let result = super::execute_changeset_status(path);
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.contains("1 pending changeset"));
    assert!(output.contains("Add feature"));
    assert!(output.contains("pkg-a"));
}

#[test]
fn test_release_version_no_changesets() {
    let temp = TempDir::new().unwrap();
    let path = create_test_workspace(&temp);

    let result = super::execute_release_version(&path, cuenv_core::DryRun::Yes);
    assert!(result.is_err());
}

#[test]
fn test_release_version_dry_run() {
    let temp = TempDir::new().unwrap();
    let path = create_test_workspace(&temp);

    // Add a changeset first
    let packages = vec![("foo".to_string(), "minor".to_string())];
    super::execute_changeset_add(
        &path,
        &packages,
        ChangesetDescription {
            summary: Some("Feature"),
            description: None,
        },
    )
    .unwrap();

    let result = super::execute_release_version(&path, cuenv_core::DryRun::Yes);
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.contains("Dry run"));
    assert!(output.contains("Version changes"));
}

#[test]
fn test_release_config_from_evaluated_env_cue_value() {
    let value = serde_json::json!({
        "name": "demo",
        "release": {
            "binary": "demo-cli",
            "targets": ["linux-x64"],
            "git": {
                "tagPrefix": "v",
                "tagType": "calver"
            },
            "packages": {
                "strategy": "fixed",
                "fixed": [["foo", "bar"]]
            },
            "changelog": {
                "path": "NEWS.md",
                "categories": [
                    { "title": "Features", "types": ["minor"] }
                ]
            },
            "backends": {
                "github": {
                    "repo": "cuenv/cuenv",
                    "draft": true
                },
                "homebrew": {
                    "tap": "cuenv/homebrew-tap",
                    "formula": "cuenv",
                    "desc": "Typed environments",
                    "homepage": "https://github.com/cuenv/cuenv",
                    "license": "AGPL-3.0-or-later",
                    "assets": "binary",
                    "tokenEnv": "TAP_TOKEN"
                },
                "crates": {
                    "tokenEnv": "CRATES_TOKEN",
                    "ordered": false
                },
                "cue": {
                    "module": "cue.dev/x/cuenv",
                    "tokenEnv": "CUE_TOKEN"
                }
            }
        }
    });

    let config = super::release_config_from_value(&value).unwrap();

    assert_eq!(config.binary.as_deref(), Some("demo-cli"));
    assert_eq!(config.targets, vec!["linux-x64"]);
    assert_eq!(config.git.tag_prefix, "v");
    assert_eq!(config.git.tag_type, TagType::Calver);
    assert_eq!(
        config.packages.strategy,
        cuenv_release::VersioningStrategy::Fixed
    );
    assert_eq!(config.changelog.path, "NEWS.md");
    assert_eq!(config.changelog.categories[0].title, "Features");

    let backends = config.backends.unwrap();
    assert!(backends.github.unwrap().draft);
    let homebrew = backends.homebrew.unwrap();
    assert_eq!(homebrew.token_env, "TAP_TOKEN");
    assert_eq!(homebrew.desc.as_deref(), Some("Typed environments"));
    assert_eq!(
        homebrew.homepage.as_deref(),
        Some("https://github.com/cuenv/cuenv")
    );
    assert_eq!(homebrew.license.as_deref(), Some("AGPL-3.0-or-later"));
    assert_eq!(homebrew.assets, cuenv_release::HomebrewAssets::Binary);
    assert_eq!(backends.crates.unwrap().token_env, "CRATES_TOKEN");
    assert_eq!(backends.cue.unwrap().token_env, "CUE_TOKEN");
}

#[test]
fn test_release_version_apply() {
    let temp = TempDir::new().unwrap();
    let path = create_test_workspace(&temp);

    // Add a changeset
    let packages = vec![("foo".to_string(), "minor".to_string())];
    super::execute_changeset_add(
        &path,
        &packages,
        ChangesetDescription {
            summary: Some("Feature"),
            description: None,
        },
    )
    .unwrap();

    // Apply version changes
    let result = super::execute_release_version(&path, cuenv_core::DryRun::No);
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.contains("Manifest files updated"));
    assert!(output.contains("Changesets have been consumed"));

    // Verify version was updated
    let manifest = CargoManifest::new(Path::new(&path));
    let version = manifest.read_workspace_version().unwrap();
    assert_eq!(version.to_string(), "1.1.0");
}

#[test]
fn test_release_publish_dry_run_human() {
    let temp = TempDir::new().unwrap();
    let path = create_test_workspace(&temp);

    let result =
        super::execute_release_publish(&path, cuenv_core::DryRun::Yes, OutputFormat::Human);
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.contains("Dry run"));
    assert!(output.contains("Publish plan"));
}

#[test]
fn test_release_publish_json() {
    let temp = TempDir::new().unwrap();
    let path = create_test_workspace(&temp);

    let result = super::execute_release_publish(&path, cuenv_core::DryRun::Yes, OutputFormat::Json);
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.contains("\"packages\""));
    assert!(output.contains("bar"));
    assert!(output.contains("foo"));
}

/// Helper function to initialize and configure a git repository for testing
fn init_git_repo(path: &str) {
    crate::test_git::init_repository(Path::new(path)).unwrap();
}

/// Helper function to create a git commit
fn create_git_commit(path: &str, message: &str) {
    crate::test_git::commit_all(Path::new(path), message).unwrap();
}

#[test]
fn test_changeset_from_commits_no_git_repo() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().to_str().unwrap();

    // Should fail because there's no git repository
    let result = super::execute_changeset_from_commits(path, None);
    assert!(result.is_err());
}

#[test]
fn test_changeset_from_commits_with_workspace() {
    let temp = create_test_dir();
    let path = create_test_workspace(&temp);

    init_git_repo(&path);
    create_git_commit(&path, "feat: add new feature");

    // Now test the function
    let result = super::execute_changeset_from_commits(&path, None);
    assert!(result.is_ok(), "Expected Ok, got error: {:?}", result.err());
    let output = result.unwrap();
    assert!(output.contains("Created changeset"));
    assert!(output.contains("conventional commit"));
}

#[test]
fn test_changeset_from_commits_no_version_bumps() {
    let temp = create_test_dir();
    let path = create_test_workspace(&temp);

    init_git_repo(&path);
    create_git_commit(&path, "chore: update deps");

    // Should return message about no version-bumping commits
    let result = super::execute_changeset_from_commits(&path, None);
    assert!(result.is_ok(), "Expected Ok, got error: {:?}", result.err());
    let output = result.unwrap();
    assert!(output.contains("No version-bumping commits"));
}

#[test]
fn test_changeset_from_commits_with_since_tag() {
    let temp = create_test_dir();
    let path = create_test_workspace(&temp);

    init_git_repo(&path);
    create_git_commit(&path, "fix: initial fix");

    // Create an annotated tag at HEAD
    let repository = gix::open(&path).unwrap();
    let head = repository.head_id().unwrap();
    let tagger = repository.committer().unwrap().unwrap();
    repository
        .tag(
            "v0.1.0",
            head,
            gix::objs::Kind::Commit,
            Some(tagger),
            "Release v0.1.0",
            gix::refs::transaction::PreviousValue::MustNotExist,
        )
        .unwrap();

    // Create a second commit (after tag) - this should be picked up
    // The file must be in a package directory for per-package analysis to detect it
    let new_file = std::path::Path::new(&path).join("crates/foo/new-feature.rs");
    std::fs::write(new_file, "// new feature").unwrap();
    create_git_commit(&path, "feat: new feature after tag");

    // Test with since_tag - should only process commits after the tag
    let result = super::execute_changeset_from_commits(&path, Some("v0.1.0"));
    assert!(result.is_ok(), "Expected Ok, got error: {:?}", result.err());
    let output = result.unwrap();
    assert!(output.contains("Created changeset"));
    assert!(output.contains("conventional commit"));
    // Should have created changeset from 1 commit (the one after the tag)
    assert!(output.contains("1 conventional commit"));
    // Only foo should be affected (not bar)
    assert!(output.contains("foo"));
}

#[test]
fn test_changeset_from_commits_with_nonexistent_tag() {
    let temp = create_test_dir();
    let path = create_test_workspace(&temp);

    init_git_repo(&path);
    create_git_commit(&path, "feat: new feature");

    // Test with non-existent tag - should return error
    let result = super::execute_changeset_from_commits(&path, Some("v0.1.0"));
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("Tag 'v0.1.0' not found"));
}
