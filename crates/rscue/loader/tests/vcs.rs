//! Tests.
#![expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, FixedOffset};
use rscue_core::{MemoryFileSystem, OsFileSystem};
use rscue_loader::SourceKind;
use rscue_loader::vcs::{self, Vcs, VcsError, VcsStatus, root_license_file};

#[test]
fn finds_a_git_worktree_via_the_supplied_file_system() {
    let fs = MemoryFileSystem::new();
    fs.add_file("/repo/.git", b"gitdir: /worktree\n");

    let vcs = vcs::new(&fs, SourceKind::Git, Path::new("/repo/nested")).unwrap();
    assert_eq!(vcs.root(), Path::new("/repo"));
}

#[test]
fn missing_git_repository_reports_the_requested_directory() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    let error = vcs::new(&OsFileSystem, SourceKind::Git, &directory).unwrap_err();

    assert_eq!(
        error.to_string(),
        format!(
            "git VCS not found in any parent of \"{}\"",
            directory.display()
        )
    );
}

#[test]
fn git_status_reports_head_and_only_checks_the_requested_paths() {
    let Some((_temp, root)) = repository_with_module() else {
        return;
    };
    let module = root.join("nested");
    fs::write(root.join("LICENSE"), "changed license\n").unwrap();

    let vcs = vcs::new(&OsFileSystem, SourceKind::Git, &module).unwrap();
    assert_eq!(vcs.root(), root);
    let status = vcs.status(&[&module]).unwrap();
    assert!(!status.uncommitted);
    assert_eq!(status.revision, "a1ad189f6703a5008715b9b0cbe36d9dab23c1f5");
    assert_eq!(
        status.commit_time.unwrap(),
        "2024-04-23T17:16:17+02:00"
            .parse::<DateTime<FixedOffset>>()
            .unwrap()
    );
    assert!(vcs.status(&[]).unwrap().uncommitted);
    fs::write(module.join("untracked.cue"), "package hello\n").unwrap();
    assert!(vcs.status(&[&module]).unwrap().uncommitted);
}

#[test]
fn git_lists_only_tracked_files_relative_to_the_requested_directory() {
    let Some((_temp, root)) = repository_with_module() else {
        return;
    };
    let vcs = vcs::new(&OsFileSystem, SourceKind::Git, &root).unwrap();

    assert_eq!(
        vcs.list_files(Path::new("nested"), &[]).unwrap(),
        ["a.cue", "cue.mod/module.cue", "z.cue"].map(PathBuf::from)
    );
    assert_eq!(
        vcs.list_files(Path::new(""), &[Path::new("LICENSE")])
            .unwrap(),
        [PathBuf::from("LICENSE")]
    );
    assert_eq!(
        vcs.list_files(&root.join("nested"), &[Path::new("ignored.cue")])
            .unwrap(),
        [] as [std::path::PathBuf; 0]
    );
}

#[test]
fn uncommitted_root_license_reports_the_relative_path() {
    let fs = MemoryFileSystem::new();
    fs.add_file("/repo/LICENSE", b"root license\n");
    let vcs = FakeVcs { uncommitted: true };

    let error = root_license_file(&fs, &vcs, Path::new("/repo/nested")).unwrap_err();
    let relative = Path::new("..").join("LICENSE");
    assert_eq!(
        error.to_string(),
        format!("VCS state is not clean for {}", relative.display())
    );
}

struct FakeVcs {
    uncommitted: bool,
}

impl Vcs for FakeVcs {
    fn root(&self) -> &Path {
        Path::new("/repo")
    }

    fn list_files(&self, _dir: &Path, _paths: &[&Path]) -> Result<Vec<PathBuf>, VcsError> {
        panic!("checking a root license should only check its status");
    }

    fn status(&self, paths: &[&Path]) -> Result<VcsStatus, VcsError> {
        assert_eq!(paths, [Path::new("/repo/LICENSE")]);
        Ok(VcsStatus {
            uncommitted: self.uncommitted,
            ..VcsStatus::default()
        })
    }
}

fn repository_with_module() -> Option<(tempfile::TempDir, PathBuf)> {
    if Command::new("git").arg("--version").output().is_err() {
        return None;
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("repo");
    let module = root.join("nested");
    fs::create_dir_all(module.join("cue.mod")).unwrap();
    fs::write(
        module.join("cue.mod/module.cue"),
        "module: \"example.org/hello@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"git\"\n",
    )
    .unwrap();
    fs::write(module.join("a.cue"), "package hello\na: 1\n").unwrap();
    fs::write(module.join("z.cue"), "package hello\nz: 2\n").unwrap();
    fs::write(root.join(".gitignore"), "/nested/ignored.cue\n").unwrap();
    fs::write(module.join("ignored.cue"), "package hello\nignored: true\n").unwrap();
    fs::write(root.join("LICENSE"), "root license\n").unwrap();
    git(&root, &["init", "-q", "--object-format=sha1"]);
    git(&root, &["add", "--all"]);
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "initial commit",
        ],
    );
    Some((temp, root))
}

fn git(directory: &Path, args: &[&str]) {
    let result = Command::new("git")
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            directory.join(".git-config-nonexistent"),
        )
        .env("GIT_AUTHOR_DATE", "2024-04-23T15:16:17Z")
        .env("GIT_COMMITTER_DATE", "2024-04-23T15:16:17Z")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
