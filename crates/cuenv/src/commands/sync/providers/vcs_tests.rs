use super::{CollectedVcsDependency, VcsSyncRequest, VcsSyncScope, sync_vcs_dependencies};
use crate::commands::sync::provider::{SyncMode, SyncOptions};
use crate::commands::sync::providers::vcs::git;
use crate::test_git::{commit_all, init_repository};
use cuenv_core::lockfile::{LOCKFILE_NAME, Lockfile};
use cuenv_core::manifest::VcsDependency;
use std::fs;
use std::io::Write;

macro_rules! sync_vcs {
    ($root:expr, $dependencies:expr, $options:expr, $scope:expr $(,)?) => {
        sync_vcs_dependencies(VcsSyncRequest {
            module_root: $root,
            dependencies: $dependencies,
            options: $options,
            scope: $scope,
        })
    };
}

#[test]
fn legacy_gitignore_section_becomes_the_cuenv_block() {
    let workspace = create_workspace();
    fs::write(
        workspace.path().join(".gitignore"),
        "target/\n\n# BEGIN cuenv vcs\nold/\n# END cuenv vcs\n",
    )
    .expect("gitignore");

    super::sync_gitignore(workspace.path(), &[".cuenv/vcs/lib/".to_string()])
        .expect("sync gitignore");
    let content = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(content.contains("target/"));
    assert!(content.contains("# BEGIN cuenv\n.cuenv/vcs/lib/\n# END cuenv"));
    assert!(!content.contains("# BEGIN cuenv vcs"));
    assert!(!content.contains("old/"));

    fs::write(
        workspace.path().join(".gitignore"),
        "# BEGIN cuenv vcs\nold/\n",
    )
    .expect("malformed gitignore");
    assert!(super::sync_gitignore(workspace.path(), &[".cuenv/vcs/lib/".to_string()]).is_err());
}

#[test]
fn invalid_materialization_paths_are_rejected() {
    let workspace = create_workspace();
    let root = workspace.path();
    assert!(super::super::paths::validate_materialization_path(root, "../dep").is_err());
    assert!(super::super::paths::validate_materialization_path(root, "/dep").is_err());
    assert!(super::super::paths::validate_materialization_path(root, ".").is_err());
    assert!(super::super::paths::validate_materialization_path(root, "./").is_err());
    assert!(super::super::paths::validate_materialization_path(root, ".git/hooks").is_err());
    assert!(super::super::paths::validate_materialization_path(root, "vendor/.git/hooks").is_err());
    assert!(
        super::super::paths::validate_materialization_path(root, ".cuenv/vcs/cache/lib").is_err()
    );
    assert!(
        super::super::paths::validate_materialization_path(root, ".cuenv/vcs/tmp/lib").is_err()
    );
    assert!(super::super::paths::validate_materialization_path(root, "vendor/de[p]").is_err());
    assert!(super::super::paths::validate_materialization_path(root, "vendor/dep").is_ok());
}

#[test]
fn syncs_vendored_dependency_from_local_repo() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };

    let output = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");

    assert!(output.contains("lib: Synced"));
    assert!(workspace.path().join("vendor/lib/lib.txt").exists());
    assert!(!workspace.path().join("vendor/lib/.git").exists());
    assert!(workspace.path().join("vendor/lib/.cuenv-vcs").exists());
    assert!(workspace.path().join("cuenv.lock").exists());
    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains("vendor/lib/.cuenv-vcs"));
}

#[test]
fn check_rejects_changed_vcs_spec() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");

    let mut changed = dependency;
    changed.spec.reference = "other".to_string();
    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    let err = sync_vcs!(
        workspace.path(),
        vec![changed],
        &options,
        VcsSyncScope::Path,
    )
    .expect_err("check should reject changed spec");
    assert!(err.to_string().contains("out of sync"));
}

#[test]
fn check_rejects_modified_vendored_content() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");
    fs::write(workspace.path().join("vendor/lib/lib.txt"), "changed\n").expect("mutate vendor");

    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect_err("check should reject modified vendor");
    assert!(err.to_string().contains("has tree"));
}

#[test]
fn unmanaged_git_target_is_not_replaced() {
    let source = create_source_repo();
    let workspace = create_workspace();
    fs::create_dir_all(workspace.path().join("vendor/lib/.git")).expect("existing checkout");
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };

    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("sync should refuse unmanaged target");
    assert!(err.to_string().contains("Refusing to overwrite unmanaged"));
}

#[test]
fn dry_run_does_not_write_workspace_cache() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    let options = SyncOptions {
        mode: SyncMode::DryRun,
        ..SyncOptions::default()
    };

    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect("dry-run should succeed");

    assert!(!workspace.path().join(".cuenv/vcs/cache").exists());
    assert!(!workspace.path().join(".cuenv/vcs/lib").exists());
    assert!(!workspace.path().join("cuenv.lock").exists());
}

#[test]
fn duplicate_names_and_paths_are_rejected() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    let mut conflicting_name = dependency.clone();
    conflicting_name.spec.reference = "HEAD".to_string();
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency.clone(), conflicting_name],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("same name with different spec should fail");
    assert!(err.to_string().contains("different configuration"));

    let mut conflicting_path = dependency;
    conflicting_path.name = "other".to_string();
    let mut normalized_conflict = conflicting_path.clone();
    normalized_conflict.name = "third".to_string();
    normalized_conflict.spec.path = "vendor/lib/".to_string();
    let err = sync_vcs!(
        workspace.path(),
        vec![conflicting_path, normalized_conflict],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("same path should fail");
    assert!(
        err.to_string().contains("overlapping paths"),
        "unexpected error: {err}"
    );
}

#[test]
fn non_vendored_dependency_updates_gitignore() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };

    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");

    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains("# BEGIN cuenv\n"));
    assert!(gitignore.contains(".cuenv/vcs/lib/"));
    assert!(gitignore.contains(".cuenv/vcs/cache/"));
    assert!(gitignore.contains(".cuenv/vcs/tmp/"));
    assert!(workspace.path().join(".cuenv/vcs/lib/.git").exists());

    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("second sync should not treat cuenv marker as dirty");

    fs::write(workspace.path().join(".cuenv/vcs/lib/lib.txt"), "changed\n")
        .expect("mutate checkout");
    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect_err("check should reject dirty checkout");
    assert!(err.to_string().contains("uncommitted changes"));
}

#[test]
fn nested_module_cache_path_is_ignored_relative_to_git_root() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let module_root = workspace.path().join("apps/api");
    fs::create_dir_all(module_root.join("cue.mod")).expect("cue module");
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };

    sync_vcs!(
        &module_root,
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");

    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains(".cuenv/vcs/lib/"));
    assert!(gitignore.contains("apps/api/.cuenv/vcs/cache/"));
    assert!(gitignore.contains("apps/api/.cuenv/vcs/tmp/"));
    assert!(module_root.join(".cuenv/vcs/cache").exists());

    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    sync_vcs!(&module_root, vec![dependency], &options, VcsSyncScope::Path)
        .expect("check should use the nested cache ignore path");
}

#[test]
fn check_update_does_not_write_workspace_cache() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");
    fs::remove_dir_all(workspace.path().join(".cuenv/vcs/cache")).expect("remove cache");

    let options = SyncOptions {
        mode: SyncMode::Check,
        update_tools: Some(Vec::new()),
        ..SyncOptions::default()
    };
    let _ = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path
    );

    assert!(!workspace.path().join(".cuenv/vcs/cache").exists());
}

#[test]
fn workspace_sync_prunes_removed_vcs_entries() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("sync should succeed");

    sync_vcs!(
        workspace.path(),
        Vec::new(),
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("prune should succeed");

    let lockfile = Lockfile::load(&workspace.path().join(LOCKFILE_NAME))
        .expect("load lockfile")
        .expect("lockfile remains");
    assert!(lockfile.vcs.is_empty());
    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(!gitignore.contains("# BEGIN cuenv"));
    assert!(!workspace.path().join(".cuenv/vcs/lib").exists());
}

#[test]
fn workspace_sync_prunes_changed_vcs_paths() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let mut dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("sync should succeed");

    dependency.spec.path = ".cuenv/vcs/lib-renamed".to_string();
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("path change should sync");

    assert!(!workspace.path().join(".cuenv/vcs/lib").exists());
    assert!(workspace.path().join(".cuenv/vcs/lib-renamed").exists());
}

#[test]
fn workspace_sync_prunes_parent_before_materializing_child_path() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let mut dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("sync should succeed");

    dependency.spec.path = ".cuenv/vcs/lib/child".to_string();
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("path change should prune old parent before materializing child");

    assert!(!workspace.path().join(".cuenv/vcs/lib/.git").exists());
    assert!(workspace.path().join(".cuenv/vcs/lib/child/.git").exists());
}

#[test]
fn workspace_sync_allows_renamed_dependency_at_same_path() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("sync should succeed");

    let mut renamed = dependency;
    renamed.name = "renamed".to_string();
    sync_vcs!(
        workspace.path(),
        vec![renamed],
        &SyncOptions::default(),
        VcsSyncScope::Workspace,
    )
    .expect("rename should reuse existing checkout");

    assert!(workspace.path().join(".cuenv/vcs/lib").exists());
    let lockfile = Lockfile::load(&workspace.path().join(LOCKFILE_NAME))
        .expect("load lockfile")
        .expect("lockfile remains");
    assert!(lockfile.find_vcs("lib").is_none());
    assert!(lockfile.find_vcs("renamed").is_some());
}

/// A sync killed after it installed a checkout and before it saved cuenv.lock
/// leaves a checkout ahead of the lockfile. The next sync must finish the job
/// rather than refuse the checkout it was about to install
/// (`specs/quint/vcs_sync.qnt`, `recoverable`).
#[test]
fn an_interrupted_sync_is_resumed_by_the_next_one() {
    let source = create_source_repo();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("first sync should succeed");
    let lockfile_path = workspace.path().join(LOCKFILE_NAME);
    let before_update = fs::read(&lockfile_path).expect("read lockfile");

    fs::write(source.path().join("lib.txt"), "newer\n").expect("change source");
    commit_all(source.path(), "newer").expect("a commit");
    let update = SyncOptions {
        update_tools: Some(Vec::new()),
        ..SyncOptions::default()
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &update,
        VcsSyncScope::Path,
    )
    .expect("update should succeed");

    // The process died after the install and before the lockfile was saved.
    fs::write(&lockfile_path, before_update).expect("restore the old lockfile");

    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &update,
        VcsSyncScope::Path,
    )
    .expect("the next sync should resume");

    let lockfile = Lockfile::load(&lockfile_path)
        .expect("load lockfile")
        .expect("lockfile remains");
    let marker = fs::read_to_string(workspace.path().join(".cuenv/vcs/lib/.cuenv-vcs"))
        .expect("ownership marker");
    assert_eq!(
        lockfile.find_vcs("lib").expect("lib is locked").commit,
        marker.trim()
    );
}

fn create_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repository(dir.path()).expect("a repository");
    dir
}

fn create_source_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repository(dir.path()).expect("a repository");
    let mut file = fs::File::create(dir.path().join("lib.txt")).expect("file");
    writeln!(file, "hello").expect("write");
    commit_all(dir.path(), "initial").expect("a commit");
    dir
}

/// Source repo with multiple top-level directories so subdir tests can
/// verify that only the requested subtree is extracted.
fn create_source_repo_with_subdirs() -> tempfile::TempDir {
    let dir = create_source_repo();
    let skills = dir.path().join(".agents/skills/example");
    fs::create_dir_all(&skills).expect("create skills subdir");
    fs::write(skills.join("SKILL.md"), "# Example skill\n").expect("write SKILL.md");
    fs::write(dir.path().join("other.txt"), "sibling content\n").expect("write sibling");
    commit_all(dir.path(), "add subdirs").expect("a commit");
    dir
}

#[test]
fn non_vendored_subdir_extracts_subdir_and_is_ignored() {
    let source = create_source_repo_with_subdirs();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "skills".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: false,
            path: ".cuenv/vcs/skills".to_string(),
            subdir: Some(".agents/skills".to_string()),
            overlay: false,
        },
    };

    let output = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("non-vendored subdir sync should succeed");
    assert!(output.contains("skills: Synced"));

    let target = workspace.path().join(".cuenv/vcs/skills");
    assert!(target.join("example/SKILL.md").exists());
    assert!(!target.join("other.txt").exists());
    assert!(!target.join(".git").exists());
    assert!(target.join(".cuenv-vcs").exists());

    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains(".cuenv/vcs/skills/"));

    let lockfile = Lockfile::load(&workspace.path().join(LOCKFILE_NAME))
        .expect("load lockfile")
        .expect("lockfile present");
    let entry = lockfile.find_vcs("skills").expect("entry present");
    assert!(!entry.vendor);
    assert_eq!(entry.subdir.as_deref(), Some(".agents/skills"));
    assert!(entry.subtree.is_some());
}

#[test]
fn subdir_invalid_values_rejected() {
    for bad in [
        "",
        "..",
        "./skills",
        "/abs",
        "a/../b",
        "glob*",
        " .agents/skills",
        ".agents/skills ",
        ".agents//skills",
        ".agents/skills/",
        "/.agents/skills",
        "a\\b",
        "--stdin",
        "-rf",
        ".agents/-evil",
    ] {
        assert!(
            super::validate_subdir(bad).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
    assert!(super::validate_subdir(".agents/skills").is_ok());
    assert_eq!(
        super::validate_subdir(".agents/skills").unwrap(),
        ".agents/skills"
    );
}

#[test]
fn subdir_materialization_extracts_only_subdir() {
    let source = create_source_repo_with_subdirs();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "skills".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: ".agents/skills".to_string(),
            subdir: Some(".agents/skills".to_string()),
            overlay: false,
        },
    };

    let output = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("subdir sync should succeed");
    assert!(output.contains("skills: Synced"));

    let target = workspace.path().join(".agents/skills");
    assert!(target.join("example/SKILL.md").exists());
    assert!(!target.join("lib.txt").exists());
    assert!(!target.join("other.txt").exists());
    assert!(!target.join(".git").exists());
    assert!(target.join(".cuenv-vcs").exists());

    let lockfile = Lockfile::load(&workspace.path().join(LOCKFILE_NAME))
        .expect("load lockfile")
        .expect("lockfile present");
    let entry = lockfile.find_vcs("skills").expect("entry present");
    assert_eq!(entry.subdir.as_deref(), Some(".agents/skills"));
    assert!(entry.subtree.is_some());
}

#[test]
fn check_rejects_modified_vendored_subdir() {
    let source = create_source_repo_with_subdirs();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "skills".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: ".agents/skills".to_string(),
            subdir: Some(".agents/skills".to_string()),
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("initial sync");
    fs::write(
        workspace.path().join(".agents/skills/example/SKILL.md"),
        "tampered\n",
    )
    .expect("mutate skill");

    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect_err("check should reject modified subdir");
    assert!(err.to_string().contains("tree"), "unexpected error: {err}");
}

#[test]
fn changing_subdir_at_same_path_rematerialises() {
    let source = create_source_repo_with_subdirs();
    // Add a second skill under a different subdir.
    let other = source.path().join(".agents/skills/other");
    fs::create_dir_all(&other).expect("create other skill dir");
    fs::write(other.join("SKILL.md"), "# Other\n").expect("write other SKILL.md");
    commit_all(source.path(), "add other").expect("a commit");

    let workspace = create_workspace();
    let mut dependency = CollectedVcsDependency {
        name: "pack".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/pack".to_string(),
            subdir: Some(".agents/skills/example".to_string()),
            overlay: false,
        },
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("first sync");
    assert!(workspace.path().join("vendor/pack/SKILL.md").exists());

    dependency.spec.subdir = Some(".agents/skills/other".to_string());
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("subdir change should re-materialise");
    let content = fs::read_to_string(workspace.path().join("vendor/pack/SKILL.md"))
        .expect("read remateralised skill");
    assert!(content.contains("# Other"));
}

#[test]
fn subdir_referencing_blob_rejected() {
    let source = create_source_repo_with_subdirs();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "blob".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/blob".to_string(),
            subdir: Some("other.txt".to_string()),
            overlay: false,
        },
    };
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("subdir pointing at a file must be rejected");
    assert!(
        err.to_string().contains("subdir") && err.to_string().contains("tree"),
        "unexpected error: {err}"
    );
}

/// Source repo whose `.agents/skills` subtree has two directory children, so
/// overlay tests can verify per-child materialization and pruning.
fn create_source_repo_with_overlay_children() -> tempfile::TempDir {
    let dir = create_source_repo();
    for child in ["example", "other"] {
        let skill = dir.path().join(format!(".agents/skills/{child}"));
        fs::create_dir_all(&skill).expect("create skill dir");
        fs::write(skill.join("SKILL.md"), format!("# {child}\n")).expect("write SKILL.md");
    }
    commit_all(dir.path(), "add overlay children").expect("a commit");
    dir
}

fn overlay_dependency(url: String) -> CollectedVcsDependency {
    CollectedVcsDependency {
        name: "skills".to_string(),
        spec: VcsDependency {
            url,
            reference: "main".to_string(),
            vendor: false,
            path: ".agents/skills".to_string(),
            subdir: Some(".agents/skills".to_string()),
            overlay: true,
        },
    }
}

#[test]
fn overlay_syncs_children_individually() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());

    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("overlay sync should succeed");

    let base = workspace.path().join(".agents/skills");
    assert!(base.join("example/SKILL.md").exists());
    assert!(base.join("other/SKILL.md").exists());
    assert!(base.join("example/.cuenv-vcs").exists());
    assert!(base.join("other/.cuenv-vcs").exists());
    // The parent dir is not itself owned: no top-level marker.
    assert!(!base.join(".cuenv-vcs").exists());

    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains(".agents/skills/example/"));
    assert!(gitignore.contains(".agents/skills/other/"));
    assert!(
        !gitignore
            .lines()
            .any(|line| line.trim() == ".agents/skills/"),
        "parent dir must not be blanket-ignored: {gitignore}"
    );

    let lockfile = Lockfile::load(&workspace.path().join(LOCKFILE_NAME))
        .expect("load lockfile")
        .expect("lockfile present");
    let entry = lockfile.find_vcs("skills").expect("entry present");
    assert!(entry.overlay);
    assert_eq!(entry.children.len(), 2);
}

#[test]
fn overlay_adopts_existing_non_overlay_materialization() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let mut dependency = overlay_dependency(source.path().display().to_string());
    dependency.spec.overlay = false;

    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("initial non-overlay sync should succeed");

    let base = workspace.path().join(".agents/skills");
    assert!(base.join(".cuenv-vcs").exists());
    assert!(base.join("example/SKILL.md").exists());

    dependency.spec.overlay = true;
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("overlay should adopt an existing managed parent");

    assert!(base.join("example/SKILL.md").exists());
    assert!(base.join("other/SKILL.md").exists());
    assert!(base.join("example/.cuenv-vcs").exists());
    assert!(base.join("other/.cuenv-vcs").exists());
    assert!(!base.join(".cuenv-vcs").exists());

    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(gitignore.contains(".agents/skills/example/"));
    assert!(gitignore.contains(".agents/skills/other/"));
    assert!(
        !gitignore
            .lines()
            .any(|line| line.trim() == ".agents/skills/"),
        "parent dir must not be blanket-ignored after migration: {gitignore}"
    );

    let lockfile = Lockfile::load(&workspace.path().join(LOCKFILE_NAME))
        .expect("load lockfile")
        .expect("lockfile present");
    let entry = lockfile.find_vcs("skills").expect("entry present");
    assert!(entry.overlay);
    assert_eq!(entry.children.len(), 2);
}

#[cfg(unix)]
#[test]
fn overlay_rejects_symlinked_parent() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());
    let outside = tempfile::tempdir().expect("outside tempdir");
    fs::create_dir_all(workspace.path().join(".agents")).expect("create agents dir");
    std::os::unix::fs::symlink(outside.path(), workspace.path().join(".agents/skills"))
        .expect("symlink parent");

    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("overlay must reject a symlinked parent");
    assert!(
        err.to_string().contains("symlinked VCS overlay parent"),
        "unexpected error: {err}"
    );
    assert!(!outside.path().join("example").exists());
}

#[test]
fn overlay_preserves_repo_local_sibling() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());

    // A hand-written skill the user keeps alongside the synced ones.
    let local = workspace.path().join(".agents/skills/local-skill");
    fs::create_dir_all(&local).expect("create local skill");
    fs::write(local.join("SKILL.md"), "# Local\n").expect("write local skill");

    for _ in 0..2 {
        sync_vcs!(
            workspace.path(),
            vec![dependency.clone()],
            &SyncOptions::default(),
            VcsSyncScope::Path,
        )
        .expect("overlay sync should succeed");
    }

    assert!(local.join("SKILL.md").exists(), "repo-local skill survives");
    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(
        !gitignore.contains("local-skill"),
        "repo-local skill must not be gitignored: {gitignore}"
    );
}

#[test]
fn overlay_prunes_dropped_child() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());

    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("initial overlay sync");
    assert!(
        workspace
            .path()
            .join(".agents/skills/other/SKILL.md")
            .exists()
    );

    // Upstream drops the `other` child.
    fs::remove_dir_all(source.path().join(".agents/skills/other")).expect("remove other");
    commit_all(source.path(), "drop other").expect("a commit");

    let options = SyncOptions {
        update_tools: Some(Vec::new()),
        ..SyncOptions::default()
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect("re-sync should prune dropped child");

    assert!(
        workspace
            .path()
            .join(".agents/skills/example/SKILL.md")
            .exists()
    );
    assert!(!workspace.path().join(".agents/skills/other").exists());
    let gitignore = fs::read_to_string(workspace.path().join(".gitignore")).expect("gitignore");
    assert!(!gitignore.contains(".agents/skills/other/"));
}

#[test]
fn overlay_refuses_unmanaged_child_collision() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());

    // Repo-local content occupying a child name the overlay wants, with no marker.
    let clash = workspace.path().join(".agents/skills/example");
    fs::create_dir_all(&clash).expect("create clashing dir");
    fs::write(clash.join("SKILL.md"), "# mine\n").expect("write clashing skill");

    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("overlay must refuse to clobber unmanaged child");
    assert!(
        err.to_string().contains("Refusing to overwrite unmanaged"),
        "unexpected error: {err}"
    );
    // Local content untouched.
    assert_eq!(
        fs::read_to_string(clash.join("SKILL.md")).expect("read"),
        "# mine\n"
    );
}

#[test]
fn overlay_rejects_file_child() {
    let source = create_source_repo_with_overlay_children();
    // Add a loose file directly under the subtree root.
    fs::write(source.path().join(".agents/skills/loose.txt"), "loose\n").expect("write loose");
    commit_all(source.path(), "add loose file").expect("a commit");

    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("overlay must reject a file child");
    assert!(
        err.to_string().contains("contains file"),
        "unexpected error: {err}"
    );
}

#[test]
fn overlay_rejects_invalid_child_name_before_materializing() {
    let source = create_source_repo_with_overlay_children();
    let invalid = source.path().join(".agents/skills/-bad");
    fs::create_dir_all(&invalid).expect("create invalid child");
    fs::write(invalid.join("SKILL.md"), "# Bad\n").expect("write invalid child");
    commit_all(source.path(), "add invalid overlay child").expect("a commit");

    let workspace = create_workspace();
    let dependency = overlay_dependency(source.path().display().to_string());
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("overlay must reject an invalid child name");
    assert!(
        err.to_string().contains("overlay child '-bad'"),
        "unexpected error: {err}"
    );
    assert!(!workspace.path().join(".agents/skills/-bad").exists());
    assert!(!workspace.path().join(LOCKFILE_NAME).exists());
}

#[test]
fn overlay_requires_subdir() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let mut dependency = overlay_dependency(source.path().display().to_string());
    dependency.spec.subdir = None;

    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("overlay without subdir must be rejected");
    assert!(
        err.to_string().contains("overlay requires a subdir"),
        "unexpected error: {err}"
    );
}

#[test]
fn overlay_rejects_vendor() {
    let source = create_source_repo_with_overlay_children();
    let workspace = create_workspace();
    let mut dependency = overlay_dependency(source.path().display().to_string());
    dependency.spec.vendor = true;

    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("overlay with vendor must be rejected");
    assert!(
        err.to_string().contains("incompatible with vendor"),
        "unexpected error: {err}"
    );
}

#[test]
fn subdir_missing_at_reference_rejected() {
    let source = create_source_repo_with_subdirs();
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "missing".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/missing".to_string(),
            subdir: Some("does/not/exist".to_string()),
            overlay: false,
        },
    };
    let err = sync_vcs!(
        workspace.path(),
        vec![dependency],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect_err("missing subdir must be rejected");
    assert!(
        err.to_string().contains("subdir"),
        "unexpected error: {err}"
    );
}

/// Let a source repository serve partial fetches, as the hosts that hold
/// large repositories do.
fn serve_partial_fetches(source: &std::path::Path) {
    let config = source.join(".git/config");
    let mut text = fs::read_to_string(&config).expect("the source's config");
    text.push_str("[uploadpack]\n\tallowFilter = true\n\tallowAnySHA1InWant = true\n");
    fs::write(&config, text).expect("the source's config");
}

#[test]
fn a_subdir_is_fetched_without_the_files_outside_it() {
    let source = create_source_repo_with_subdirs();
    serve_partial_fetches(source.path());
    let url = source.path().display().to_string();
    let commit =
        git::head_commit(&git::open(source.path()).expect("the source")).expect("its HEAD");
    let scratch = tempfile::tempdir().expect("tempdir");
    let repository = git::init(scratch.path()).expect("a scratch repository");

    git::fetch_directory(
        &repository,
        git::Directory {
            url: &url,
            commit: &commit,
            subdir: ".agents/skills",
        },
    )
    .expect("the subdir");

    let has = |path: &str| {
        let entry = git::entry_at(&repository, &commit, path)
            .expect("the commit's tree")
            .expect("an entry");
        let id = gix::ObjectId::from_hex(entry.id.as_bytes()).expect("a hash");
        repository.has_object(id)
    };
    assert!(has(".agents/skills/example/SKILL.md"));
    assert!(!has("other.txt"), "a file outside the subdir was fetched");
    assert!(!has("lib.txt"), "a file outside the subdir was fetched");

    let subtree = git::entry_at(&repository, &commit, ".agents/skills")
        .expect("the commit's tree")
        .expect("the subdir");
    let exported = scratch.path().join("exported");
    git::export_tree(&repository, &subtree.id, &exported).expect("the files");
    assert_eq!(
        fs::read_to_string(exported.join("example/SKILL.md")).expect("the skill"),
        "# Example skill\n"
    );
}

#[test]
fn a_subdir_syncs_from_a_source_that_serves_partial_fetches() {
    let source = create_source_repo_with_subdirs();
    serve_partial_fetches(source.path());
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "skills".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: ".agents/skills".to_string(),
            subdir: Some(".agents/skills".to_string()),
            overlay: false,
        },
    };

    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("subdir sync should succeed");

    let target = workspace.path().join(".agents/skills");
    assert!(target.join("example/SKILL.md").exists());
    assert!(!target.join("other.txt").exists());
    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect("the materialized subdir matches the lockfile");
}

#[test]
fn a_vendored_tree_is_written_and_verified_through_its_filters() {
    let source = tempfile::tempdir().expect("tempdir");
    init_repository(source.path()).expect("a repository");
    fs::write(
        source.path().join(".gitattributes"),
        "*.txt text eol=crlf\n",
    )
    .expect("the attributes");
    fs::write(source.path().join("notes.txt"), "one\ntwo\n").expect("a text file");
    fs::write(source.path().join("data.bin"), "one\ntwo\n").expect("a file without a filter");
    commit_all(source.path(), "initial").expect("a commit");
    let workspace = create_workspace();
    let dependency = CollectedVcsDependency {
        name: "lib".to_string(),
        spec: VcsDependency {
            url: source.path().display().to_string(),
            reference: "main".to_string(),
            vendor: true,
            path: "vendor/lib".to_string(),
            subdir: None,
            overlay: false,
        },
    };

    sync_vcs!(
        workspace.path(),
        vec![dependency.clone()],
        &SyncOptions::default(),
        VcsSyncScope::Path,
    )
    .expect("sync should succeed");

    // The checkout filter ran on the way out.
    let vendored = workspace.path().join("vendor/lib");
    assert_eq!(
        fs::read_to_string(vendored.join("notes.txt")).expect("the text file"),
        "one\r\ntwo\r\n"
    );
    assert_eq!(
        fs::read_to_string(vendored.join("data.bin")).expect("the other file"),
        "one\ntwo\n"
    );
    // It is undone on the way in, so the directory is still the locked tree.
    let options = SyncOptions {
        mode: SyncMode::Check,
        ..SyncOptions::default()
    };
    sync_vcs!(
        workspace.path(),
        vec![dependency],
        &options,
        VcsSyncScope::Path,
    )
    .expect("the filtered files hash to the locked tree");
}
