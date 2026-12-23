//! `cuenv release prepare` for projects that version every crate together.
//!
//! With `release.packages.strategy: "fixed"` a release is one version for the
//! whole workspace, and the release commit is the same set of edits every
//! time: the workspace version, the internal `[workspace.dependencies]`, every
//! lockfile that pins a workspace crate, and the release notes. This module
//! writes all of them and commits them as `release: X.Y.Z`.

use cuenv_release::{
    BumpType, CargoManifest, CommitParser, ConventionalCommit, ReleaseConfig, ReleaseNotes,
    TagSelection, Version, render_release_notes, update_lockfile_versions,
};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use super::prepare::{ReleasePrepareOptions, create_branch_and_commit};

/// What a lockstep release will change.
struct LockstepPlan {
    current: Version,
    next: Version,
    packages: HashSet<String>,
    locks: Vec<PathBuf>,
    notes: Option<PathBuf>,
    title: String,
    repository_url: Option<String>,
    commits: Vec<ConventionalCommit>,
}

/// Prepares the release commit for a project that versions its crates together.
///
/// # Errors
///
/// Returns an error if the commits, manifests or lockfiles cannot be read or
/// written, or the requested version is not newer than the current one.
pub(super) fn execute_lockstep_prepare(
    opts: &ReleasePrepareOptions,
    root: &Path,
    release: &ReleaseConfig,
) -> cuenv_core::Result<String> {
    let plan = match plan(opts, root, release)? {
        Ok(plan) => plan,
        Err(nothing) => return Ok(nothing),
    };

    let mut output = format!("Release {} -> {}\n", plan.current, plan.next);
    let _ = writeln!(
        output,
        "  Cargo.toml: [workspace.package] and internal dependencies"
    );
    for lock in &plan.locks {
        let _ = writeln!(output, "  {}", display_relative(root, lock));
    }
    if let Some(notes) = &plan.notes {
        let _ = writeln!(
            output,
            "  {} (draft from {} commits)",
            display_relative(root, notes),
            plan.commits.len()
        );
    }
    if opts.dry_run.is_dry_run() {
        let _ = writeln!(output, "\n[DRY RUN] No changes applied.");
        return Ok(output);
    }

    ensure_clean(root)?;
    apply(root, &plan)?;

    let branch = opts
        .branch
        .clone()
        .unwrap_or_else(|| format!("release/{}", plan.next));
    create_branch_and_commit(root, &branch, &format!("release: {}", plan.next))?;
    let _ = writeln!(
        output,
        "\nCommitted `release: {}` to branch '{branch}'.\n\
         Edit the release notes, then push the branch and open a pull request. \
         After it merges, run `cuenv release check` on main before tagging.",
        plan.next
    );
    Ok(output)
}

/// Refuses to list the changes since the last release from tags that are out of
/// date. The workspace is at `current`, so that release has a tag; when the
/// repository has version tags but not that one, the clone has not fetched
/// them, and the boundary found would be an older release and the notes would
/// repeat every release since.
fn ensure_tags_are_current(
    root: &Path,
    current_tag: &str,
    selection: TagSelection<'_>,
) -> cuenv_core::Result<()> {
    if selection.since_tag.is_some() {
        return Ok(());
    }
    let presence = CommitParser::tag_presence(root, current_tag, selection)
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read tags: {e}")))?;
    if presence.has_any_version_tag && !presence.has_tag {
        return Err(cuenv_core::Error::configuration(format!(
            "The workspace is at a version whose tag '{current_tag}' is not in this repository, \
             so the last release cannot be found and the notes would list releases that are \
             already out. Fetch the tags (`git fetch --tags origin`), or pass --since to name \
             the boundary."
        )));
    }
    Ok(())
}

/// Works out the next version and the files to change. The inner `Err` is the
/// message for a release that has nothing to release.
fn plan(
    opts: &ReleasePrepareOptions,
    root: &Path,
    release: &ReleaseConfig,
) -> cuenv_core::Result<Result<LockstepPlan, String>> {
    let manifest = CargoManifest::new(root);
    let current = manifest
        .read_workspace_version()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read version: {e}")))?;

    let selection = TagSelection {
        since_tag: opts.since.as_deref(),
        tag_prefix: &release.git.tag_prefix,
        tag_type: release.git.tag_type,
    };
    ensure_tags_are_current(
        root,
        &release.git.format_tag(&current.to_string()),
        selection,
    )?;
    let commits = CommitParser::parse_since_tag(root, selection)
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to parse commits: {e}")))?;

    let next = if let Some(requested) = &opts.version {
        requested.parse::<Version>().map_err(|e| {
            cuenv_core::Error::configuration(format!("Invalid version '{requested}': {e}"))
        })?
    } else {
        let bump = CommitParser::aggregate_bump(&commits);
        if bump == BumpType::None {
            return Ok(Err(
                "No version-bumping commits since the last tag. Nothing to release.\n\
                 Pass --version to release anyway."
                    .to_string(),
            ));
        }
        current.bump(current.adjusted_bump_type(bump))
    };
    ensure_newer(&current, &next)?;

    let own_versions = manifest
        .independently_versioned_package_names()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read packages: {e}")))?;
    let packages: HashSet<String> = manifest
        .package_names()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read packages: {e}")))?
        .into_iter()
        .filter(|name| !own_versions.contains(name))
        .collect();
    let notes_directory = root.join("docs/releases");
    let notes = notes_directory
        .is_dir()
        .then(|| notes_directory.join(format!("{next}.md")))
        .filter(|path| !path.exists());
    let title = super::binaries::release_binary_name(&manifest, release.binary.as_deref())?;

    Ok(Ok(LockstepPlan {
        current,
        next,
        packages,
        locks: super::check::cargo_locks(root),
        notes,
        title,
        repository_url: repository_url(root, release),
        commits,
    }))
}

/// Refuses a working tree with uncommitted changes or untracked files: the
/// release commit takes every change in the tree, so anything else in it would ship in the release.
fn ensure_clean(root: &Path) -> cuenv_core::Result<()> {
    let repo = gix::discover(root).map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to open the git repository: {e}"))
    })?;
    let dirty = repo.is_dirty().map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to read the working tree status: {e}"))
    })?;
    if dirty {
        return Err(cuenv_core::Error::configuration(
            "The working tree has uncommitted changes, and the release commit would include them. \
             Commit or stash them first.",
        ));
    }
    let untracked = untracked_files(&repo)?;
    if let Some(first) = untracked.first() {
        return Err(cuenv_core::Error::configuration(format!(
            "The working tree has {} untracked file(s) that are not ignored (first: {}), \
             and the release commit would include them. Remove, commit or gitignore them first.",
            untracked.len(),
            first.display()
        )));
    }
    Ok(())
}

/// Files in the working tree that are neither tracked nor gitignored.
fn untracked_files(repo: &gix::Repository) -> cuenv_core::Result<Vec<std::path::PathBuf>> {
    let workdir = repo
        .workdir()
        .ok_or_else(|| cuenv_core::Error::configuration("Cannot release from a bare repository"))?;
    let index = repo.open_index().map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to open the git index: {e}"))
    })?;
    let tracked = index
        .entries()
        .iter()
        .map(|entry| {
            gix::path::from_bstr(entry.path(&index))
                .map(std::borrow::Cow::into_owned)
                .map_err(|e| {
                    cuenv_core::Error::configuration(format!(
                        "Cannot use a path of the git index: {e}"
                    ))
                })
        })
        .collect::<cuenv_core::Result<std::collections::HashSet<std::path::PathBuf>>>()?;
    let mut found: Vec<std::path::PathBuf> = ignore::WalkBuilder::new(workdir)
        .hidden(false)
        .build()
        .flatten()
        .filter(|entry| entry.path().is_file() || entry.path().is_symlink())
        .filter_map(|entry| {
            entry
                .path()
                .strip_prefix(workdir)
                .ok()
                .map(std::path::Path::to_path_buf)
        })
        .filter(|rel| !rel.starts_with(".git") && !tracked.contains(rel))
        .collect();
    found.sort();
    Ok(found)
}

fn ensure_newer(current: &Version, next: &Version) -> cuenv_core::Result<()> {
    let newer = match (
        semver::Version::parse(&next.to_string()),
        semver::Version::parse(&current.to_string()),
    ) {
        (Ok(next), Ok(current)) => next > current,
        _ => next != current,
    };
    if newer {
        Ok(())
    } else {
        Err(cuenv_core::Error::configuration(format!(
            "Release version {next} must be newer than the current version {current}"
        )))
    }
}

fn apply(root: &Path, plan: &LockstepPlan) -> cuenv_core::Result<()> {
    let manifest = CargoManifest::new(root);
    let configuration = |what: &str, e: cuenv_release::error::Error| {
        cuenv_core::Error::configuration(format!("Failed to update {what}: {e}"))
    };

    manifest
        .update_workspace_version(&plan.next)
        .map_err(|e| configuration("the workspace version", e))?;
    let versions: HashMap<String, Version> = plan
        .packages
        .iter()
        .map(|name| (name.clone(), plan.next.clone()))
        .collect();
    manifest
        .update_workspace_dependency_versions(&versions)
        .map_err(|e| configuration("the workspace dependency versions", e))?;
    for lock in &plan.locks {
        update_lockfile_versions(lock, &plan.packages, &plan.next)
            .map_err(|e| configuration(&display_relative(root, lock), e))?;
    }
    let tracked = super::stability::tracks_stability(root);
    if let Some(notes) = &plan.notes {
        let version = plan.next.to_string();
        let mut text = render_release_notes(&ReleaseNotes {
            title: &plan.title,
            version: &version,
            commits: &plan.commits,
            repository_url: plan.repository_url.as_deref(),
        });
        if tracked {
            text.push_str(&super::stability::take_unreleased(root)?);
        }
        std::fs::write(notes, text).map_err(|e| {
            cuenv_core::Error::configuration(format!("Failed to write {}: {e}", notes.display()))
        })?;
    }
    if tracked {
        let existing = root.join(format!("docs/releases/{}.md", plan.next));
        if plan.notes.is_none() && existing.is_file() {
            // Notes that already exist are not rewritten; what the draft
            // collected is merged into them.
            super::stability::merge_unreleased(root, &existing)?;
        }
        super::stability::refresh_baseline(root, &plan.next.to_string())?;
    }
    Ok(())
}

fn display_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[cfg(feature = "github")]
fn repository_url(root: &Path, release: &ReleaseConfig) -> Option<String> {
    super::binaries::release_repo(root, release)
        .map(|(owner, repo)| format!("https://github.com/{owner}/{repo}"))
}

#[cfg(not(feature = "github"))]
fn repository_url(_root: &Path, _release: &ReleaseConfig) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn newer(current: &str, next: &str) -> bool {
        ensure_newer(&current.parse().unwrap(), &next.parse().unwrap()).is_ok()
    }

    fn tagged_repository(tags: &[&str]) -> TempDir {
        let temp = TempDir::new().unwrap();
        let repo = gix::init(temp.path()).unwrap();
        let signature = gix::actor::SignatureRef {
            name: "Test".into(),
            email: "test@example.com".into(),
            time: "1700000000 +0000",
        };
        let tree = repo.empty_tree().id;
        let commit = repo
            .commit_as(
                signature,
                signature,
                "HEAD",
                "feat: one",
                tree,
                None::<gix::ObjectId>,
            )
            .unwrap()
            .detach();
        for tag in tags {
            repo.tag_reference(*tag, commit, gix::refs::transaction::PreviousValue::Any)
                .unwrap();
        }
        temp
    }

    #[test]
    fn stale_tags_are_refused_rather_than_listing_old_releases() {
        let selection = TagSelection::default();

        // The workspace is at 0.83.0 but this clone only has 0.79.0.
        let stale = tagged_repository(&["0.79.0"]);
        let error = ensure_tags_are_current(stale.path(), "0.83.0", selection)
            .unwrap_err()
            .to_string();
        assert!(error.contains("0.83.0"), "{error}");
        assert!(error.contains("git fetch --tags"), "{error}");

        // An explicit boundary is the caller's choice.
        let explicit = TagSelection {
            since_tag: Some("0.79.0"),
            ..selection
        };
        assert!(ensure_tags_are_current(stale.path(), "0.83.0", explicit).is_ok());

        // Current tags, and a repository that has never been released.
        let current = tagged_repository(&["0.79.0", "0.83.0"]);
        assert!(ensure_tags_are_current(current.path(), "0.83.0", selection).is_ok());
        let untagged = tagged_repository(&[]);
        assert!(ensure_tags_are_current(untagged.path(), "0.1.0", selection).is_ok());
    }

    #[test]
    fn a_release_must_be_newer_than_the_current_version() {
        assert!(newer("0.82.0", "0.83.0"));
        assert!(newer("0.82.0", "0.82.1"));
        assert!(newer("0.82.9", "0.83.0"));
        assert!(!newer("0.82.0", "0.82.0"));
        assert!(!newer("0.82.0", "0.81.9"));
    }

    #[test]
    fn applying_a_plan_rewrites_versions_lockfiles_and_notes() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/foo\"]\n\n[workspace.package]\nversion = \"1.2.3\"\n\n\
             [workspace.dependencies]\nfoo = { path = \"crates/foo\", version = \"1.2.3\" }\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("crates/foo")).unwrap();
        fs::write(
            root.join("crates/foo/Cargo.toml"),
            "[package]\nname = \"foo\"\nversion.workspace = true\n",
        )
        .unwrap();
        let lock = "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"1.2.3\"\n";
        fs::write(root.join("Cargo.lock"), lock).unwrap();
        fs::create_dir_all(root.join("apps/app")).unwrap();
        fs::write(root.join("apps/app/Cargo.lock"), lock).unwrap();
        fs::create_dir_all(root.join("docs/releases")).unwrap();

        let plan = LockstepPlan {
            current: Version::new(1, 2, 3),
            next: Version::new(1, 3, 0),
            packages: ["foo".to_string()].into_iter().collect(),
            locks: super::super::check::cargo_locks(root),
            notes: Some(root.join("docs/releases/1.3.0.md")),
            title: "foo".to_string(),
            repository_url: None,
            commits: Vec::new(),
        };
        apply(root, &plan).unwrap();

        let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert!(manifest.contains("[workspace.package]\nversion = \"1.3.0\""));
        assert!(manifest.contains("path = \"crates/foo\", version = \"1.3.0\""));
        for lock in ["Cargo.lock", "apps/app/Cargo.lock"] {
            let text = fs::read_to_string(root.join(lock)).unwrap();
            assert!(text.contains("version = \"1.3.0\""), "{lock}: {text}");
        }
        assert!(
            fs::read_to_string(root.join("docs/releases/1.3.0.md"))
                .unwrap()
                .starts_with("# foo 1.3.0\n")
        );
    }

    #[test]
    fn existing_notes_receive_the_unreleased_draft_instead_of_losing_it() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("docs/releases")).unwrap();
        fs::create_dir_all(root.join("tests/schema-compat/testdata/stable/tasks")).unwrap();
        fs::write(
            root.join("docs/releases/1.3.0.md"),
            "# foo 1.3.0\n\nBy hand.\n",
        )
        .unwrap();
        fs::write(
            root.join("docs/releases/unreleased.md"),
            "## Adopters\n\n- Expect a new job.\n",
        )
        .unwrap();

        let plan = LockstepPlan {
            current: Version::new(1, 2, 3),
            next: Version::new(1, 3, 0),
            packages: HashSet::new(),
            locks: Vec::new(),
            notes: None,
            title: "foo".to_string(),
            repository_url: None,
            commits: Vec::new(),
        };
        apply(root, &plan).unwrap();

        let notes = fs::read_to_string(root.join("docs/releases/1.3.0.md")).unwrap();
        assert!(notes.contains("By hand."), "{notes}");
        assert!(
            notes.contains("## Adopters\n\n- Expect a new job."),
            "{notes}"
        );
        assert!(!root.join("docs/releases/unreleased.md").exists());
    }

    mod dirty_tree {
        use super::*;
        use proptest::prelude::*;

        /// A repository whose one commit holds `files`, checked out on disk.
        fn committed(root: &std::path::Path, files: &[(String, String)]) {
            let repo = gix::init(root).unwrap();
            let mut editor = repo.edit_tree(repo.empty_tree().id).unwrap();
            for (name, text) in files {
                fs::write(root.join(name), text).unwrap();
                let blob = repo.write_blob(text.as_bytes()).unwrap().detach();
                editor
                    .upsert(name, gix::object::tree::EntryKind::Blob, blob)
                    .unwrap();
            }
            let tree = editor.write().unwrap().detach();
            let signature = gix::actor::SignatureRef {
                name: "Test".into(),
                email: "test@example.com".into(),
                time: "1700000000 +0000",
            };
            repo.commit_as(
                signature,
                signature,
                "HEAD",
                "initial",
                tree,
                None::<gix::ObjectId>,
            )
            .unwrap();
            let index = repo.index_from_tree(&tree).unwrap();
            let mut index = gix::index::File::from_state(index.into(), repo.index_path());
            index
                .write(
                    gix::index::write::Options::default(),
                    gix_fs::SharedPermissions::default(),
                )
                .unwrap();
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(16))]

            #[test]
            fn a_clean_tree_is_accepted(
                names in proptest::collection::btree_set("[a-z]{1,8}\\.txt", 1..5),
                text in "[ -~]{0,40}",
            ) {
                let temp = TempDir::new().unwrap();
                let files: Vec<(String, String)> =
                    names.into_iter().map(|name| (name, text.clone())).collect();
                committed(temp.path(), &files);
                prop_assert!(ensure_clean(temp.path()).is_ok());
            }

            #[test]
            fn an_untracked_file_is_refused(
                names in proptest::collection::btree_set("[a-z]{1,8}\\.txt", 1..5),
                text in "[ -~]{0,40}",
            ) {
                let temp = TempDir::new().unwrap();
                let files: Vec<(String, String)> =
                    names.into_iter().map(|name| (name, text.clone())).collect();
                committed(temp.path(), &files);
                fs::create_dir(temp.path().join("target-main")).unwrap();
                fs::write(temp.path().join("target-main/artifact"), "x").unwrap();
                let error = ensure_clean(temp.path()).unwrap_err().to_string();
                prop_assert!(error.contains("untracked"), "{error}");
            }

            #[test]
            fn any_change_to_a_tracked_file_is_refused(
                names in proptest::collection::btree_set("[a-z]{1,8}\\.txt", 1..5),
                text in "[ -~]{0,40}",
                extra in "[ -~]{1,10}",
                pick in any::<usize>(),
                delete in any::<bool>(),
            ) {
                let temp = TempDir::new().unwrap();
                let files: Vec<(String, String)> =
                    names.into_iter().map(|name| (name, text.clone())).collect();
                committed(temp.path(), &files);
                let target = &files[pick % files.len()].0;
                if delete {
                    fs::remove_file(temp.path().join(target)).unwrap();
                } else {
                    fs::write(temp.path().join(target), format!("{text}{extra}")).unwrap();
                }
                let error = ensure_clean(temp.path()).unwrap_err().to_string();
                prop_assert!(error.contains("uncommitted changes"), "{error}");
            }
        }
    }
}
