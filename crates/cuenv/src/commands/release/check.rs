//! `cuenv release check`: verify a commit is ready to be tagged.
//!
//! A release tag is cut from a commit that must be the tip of the default
//! branch, carry one version everywhere it is written down, and have passed
//! every workflow that guards a release. The check reads all of that without
//! changing anything, so it can run before the tag command is handed out.

use cuenv_release::{CargoManifest, ReleaseConfig};
use serde::Deserialize;
use std::collections::HashSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// Whether the check asks GitHub for the workflow runs of the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CiCheck {
    /// Require `release.requiredWorkflows` to have passed on the commit.
    #[default]
    Run,
    /// Check the repository only; used offline and in tests.
    Skip,
}

/// Options for the `release check` command.
#[derive(Debug, Clone, Default)]
pub struct ReleaseCheckOptions {
    /// Project root path.
    pub path: String,
    /// Version about to be released (default: from `Cargo.toml`).
    pub version: Option<String>,
    /// Whether to query GitHub for the commit's workflow runs.
    pub ci: CiCheck,
}

impl ReleaseCheckOptions {
    /// Creates options for the project at `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    /// Sets the version to check.
    #[must_use]
    pub fn with_version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }

    /// Sets whether GitHub is queried.
    #[must_use]
    pub const fn with_ci(mut self, ci: CiCheck) -> Self {
        self.ci = ci;
        self
    }
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// What was checked.
    pub subject: String,
    /// Why it failed, or `None` when it passed.
    pub problem: Option<String>,
}

impl Finding {
    pub(super) fn pass(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            problem: None,
        }
    }

    pub(super) fn fail(subject: impl Into<String>, problem: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            problem: Some(problem.into()),
        }
    }
}

/// The outcome of `release check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseCheckReport {
    /// Version that was checked.
    pub version: String,
    /// Every check that ran.
    pub findings: Vec<Finding>,
}

impl ReleaseCheckReport {
    /// Whether every check passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.findings.iter().all(|f| f.problem.is_none())
    }

    /// Renders the report as text.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!("Release check for {}\n", self.version);
        for finding in &self.findings {
            match &finding.problem {
                None => {
                    let _ = writeln!(out, "  ok    {}", finding.subject);
                }
                Some(problem) => {
                    let _ = writeln!(out, "  FAIL  {}: {problem}", finding.subject);
                }
            }
        }
        out
    }
}

/// Execute the `release check` command.
///
/// # Errors
///
/// Returns an error when the repository cannot be read. A failed check is not
/// an error: it is a finding in the report.
pub async fn execute_release_check(
    opts: ReleaseCheckOptions,
) -> cuenv_core::Result<ReleaseCheckReport> {
    let root = Path::new(&opts.path).canonicalize().map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to resolve path '{}': {e}", opts.path))
    })?;
    let release = super::implementation::load_release_config(&root)?;
    let manifest = CargoManifest::new(&root);
    let version = super::binaries::release_binary_version(opts.version, &manifest)?;

    let mut findings = check_versions(&root, &version)?;
    findings.extend(check_release_notes(&root, &version));
    findings.extend(check_stability_baseline(&root, &version));
    findings.extend(check_cue_module(&root, &release, &version));
    findings.extend(check_git(&root, &release, &version));
    if opts.ci == CiCheck::Run {
        findings.extend(check_workflows(&root, &release).await);
    }
    Ok(ReleaseCheckReport { version, findings })
}

/// Checks that every place the version is written agrees with `version`.
fn check_versions(root: &Path, version: &str) -> cuenv_core::Result<Vec<Finding>> {
    let manifest = CargoManifest::new(root);
    let workspace = manifest
        .read_workspace_version()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read version: {e}")))?
        .to_string();
    let mut findings = vec![version_finding(
        "[workspace.package].version",
        &workspace,
        version,
    )];

    let root_manifest = read_toml(&root.join("Cargo.toml"))?;
    let dependencies = root_manifest
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table);
    let own_versions = manifest
        .independently_versioned_package_names()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read packages: {e}")))?;
    let mut workspace_packages: HashSet<String> = manifest
        .package_names()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read packages: {e}")))?
        .into_iter()
        .filter(|name| !own_versions.contains(name))
        .collect();
    let mut internal_dependencies = 0_usize;
    let mut stale_dependencies = 0_usize;
    for (name, dependency) in dependencies.into_iter().flatten() {
        // Only dependencies on workspace crates carry both a path and a version.
        let (Some(dependency), true) = (dependency.as_table(), dependency.get("path").is_some())
        else {
            continue;
        };
        if own_versions.contains(name) {
            continue;
        }
        workspace_packages.insert(name.clone());
        if let Some(declared) = dependency.get("version").and_then(toml::Value::as_str) {
            internal_dependencies += 1;
            if declared != version {
                stale_dependencies += 1;
                let subject = format!("[workspace.dependencies] {name}");
                findings.push(version_finding(&subject, declared, version));
            }
        }
    }
    if internal_dependencies > 0 && stale_dependencies == 0 {
        findings.push(Finding::pass(format!(
            "[workspace.dependencies] {internal_dependencies} internal crate(s) are {version}"
        )));
    }

    let pins = LockPins {
        root,
        packages: &workspace_packages,
        version,
    };
    let locks = cargo_locks(root);
    if !locks.contains(&root.join("Cargo.lock")) {
        findings.push(Finding::fail(
            "Cargo.lock",
            "is missing, so no crate version can be checked",
        ));
    }
    for lock in locks {
        let (finding, seen) = check_lock(&pins, &lock)?;
        // A tool's own workspace may pin none of ours; the root's lock must.
        if seen == 0 && lock.parent() == Some(root) {
            findings.push(Finding::fail(
                "Cargo.lock",
                format!("pins none of the workspace crates, expected them at {version}"),
            ));
        } else {
            findings.push(finding);
        }
    }
    Ok(findings)
}

fn version_finding(subject: &str, found: &str, expected: &str) -> Finding {
    if found == expected {
        Finding::pass(format!("{subject} is {expected}"))
    } else {
        Finding::fail(subject, format!("is {found}, expected {expected}"))
    }
}

/// Directories that never hold a lockfile of the project's own.
const NOT_PROJECT_DIRECTORIES: [&str; 4] = ["target", "node_modules", "dist", "cue.mod"];

/// Every `Cargo.lock` of the project: the root's, and the lockfile of each
/// independent workspace below it (an app, a fuzz harness, a tool), which pins
/// the workspace crates it depends on by path. A workspace that is not listed
/// anywhere is still found, so a new one cannot be left at an old version.
pub(super) fn cargo_locks(root: &Path) -> Vec<PathBuf> {
    const DEEPEST_WORKSPACE: usize = 4;
    let mut locks: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .max_depth(DEEPEST_WORKSPACE)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.depth() == 0
                || !(entry.file_type().is_dir()
                    && (name.starts_with('.') || NOT_PROJECT_DIRECTORIES.contains(&name.as_ref())))
        })
        .flatten()
        .filter(|entry| entry.file_type().is_file() && entry.file_name() == "Cargo.lock")
        .map(walkdir::DirEntry::into_path)
        .collect();
    locks.sort();
    locks
}

/// What a lockfile must pin its workspace crates to.
struct LockPins<'a> {
    root: &'a Path,
    packages: &'a HashSet<String>,
    version: &'a str,
}

/// Checks the entries of a lockfile that are workspace crates: they have no
/// registry source, and their version must be the release version. Returns
/// the finding and how many such entries the lockfile holds.
fn check_lock(pins: &LockPins<'_>, lock: &Path) -> cuenv_core::Result<(Finding, usize)> {
    let LockPins {
        root,
        packages: workspace_packages,
        version,
    } = *pins;
    let label = lock
        .strip_prefix(root)
        .unwrap_or(lock)
        .display()
        .to_string();
    let parsed = read_toml(lock)?;
    let mut stale = Vec::new();
    let mut seen = 0_usize;
    let packages = parsed
        .get("package")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten();
    for package in packages {
        let (Some(name), Some(found)) = (
            package.get("name").and_then(toml::Value::as_str),
            package.get("version").and_then(toml::Value::as_str),
        ) else {
            continue;
        };
        if package.get("source").is_some() || !workspace_packages.contains(name) {
            continue;
        }
        seen += 1;
        if found != version {
            stale.push(format!("{name} {found}"));
        }
    }
    let finding = if stale.is_empty() {
        Finding::pass(format!(
            "{label} pins {seen} workspace crate(s) at {version}"
        ))
    } else {
        Finding::fail(
            label,
            format!("expected {version}, found {}", summarize(&stale)),
        )
    };
    Ok((finding, seen))
}

/// The first few entries of `items`, then how many more there are.
fn summarize(items: &[String]) -> String {
    const SHOWN: usize = 3;
    let mut text = items
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > SHOWN {
        let _ = write!(text, " and {} more", items.len() - SHOWN);
    }
    text
}

fn read_toml(path: &Path) -> cuenv_core::Result<toml::Value> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to read {}: {e}", path.display()))
    })?;
    toml::from_str::<toml::Value>(&text).map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to parse {}: {e}", path.display()))
    })
}

/// A project that publishes its CUE module needs a module path whose major
/// version is the release's: the registry refuses the publish otherwise.
fn check_cue_module(root: &Path, release: &ReleaseConfig, version: &str) -> Option<Finding> {
    release.backends.as_ref()?.cue.as_ref()?;
    let subject = "CUE module major version";
    Some(
        match cuenv_release::CueRegistryBackend::check_module_major(root, version) {
            Ok(()) => Finding::pass(subject),
            Err(error) => Finding::fail(subject, error.to_string()),
        },
    )
}

/// A project that keeps release notes in `docs/releases/` needs notes for the
/// version it is about to tag.
fn check_release_notes(root: &Path, version: &str) -> Option<Finding> {
    let directory = root.join("docs/releases");
    if !directory.is_dir() {
        return None;
    }
    let notes = directory.join(format!("{version}.md"));
    Some(if notes.is_file() {
        Finding::pass(format!("docs/releases/{version}.md exists"))
    } else {
        Finding::fail(
            format!("docs/releases/{version}.md"),
            "release notes are missing",
        )
    })
}

/// A project that promises stable fixtures needs the baseline of the version it
/// is about to tag, and its deprecations in that version's notes.
fn check_stability_baseline(root: &Path, version: &str) -> Vec<Finding> {
    if !super::stability::tracks_stability(root) {
        return Vec::new();
    }
    let mut findings = Vec::new();
    findings.push(match super::stability::baseline_version(root) {
        Some(found) if found == version => {
            Finding::pass(format!("stable fixtures baseline is {version}"))
        }
        Some(found) => Finding::fail(
            "stable fixtures baseline",
            format!("is {found}, expected {version}: `cuenv release prepare` refreshes it"),
        ),
        None => Finding::fail(
            "stable fixtures baseline",
            "there is not exactly one baseline under tests/schema-compat/testdata/released",
        ),
    });
    if super::stability::unreleased_notes(root).exists() {
        findings.push(Finding::fail(
            "docs/releases/unreleased.md",
            "deprecations were not moved into the release notes: `cuenv release prepare` does that",
        ));
    }
    findings
}

/// Checks that HEAD is the tip of the default branch and the tag is free.
fn check_git(root: &Path, release: &ReleaseConfig, version: &str) -> Vec<Finding> {
    let repo = match gix::discover(root) {
        Ok(repo) => repo,
        Err(e) => return vec![Finding::fail("git repository", e.to_string())],
    };
    let mut findings = Vec::new();

    let branch = &release.git.default_branch;
    let tip = repo
        .find_reference(format!("refs/remotes/origin/{branch}").as_str())
        .ok()
        .map(|reference| reference.id().detach());
    match (repo.head_id().ok().map(gix::Id::detach), tip) {
        (Some(head), Some(tip)) if head == tip => {
            findings.push(Finding::pass(format!("HEAD is origin/{branch} ({head})")));
        }
        (Some(head), Some(tip)) => findings.push(Finding::fail(
            format!("HEAD is origin/{branch}"),
            format!("HEAD is {head}, origin/{branch} is {tip}; fetch and release from the tip"),
        )),
        (None, _) => findings.push(Finding::fail("HEAD", "the repository has no commits")),
        (_, None) => findings.push(Finding::fail(
            format!("HEAD is origin/{branch}"),
            format!("no origin/{branch} reference; fetch it first"),
        )),
    }

    let tag = release.git.format_tag(version);
    if repo
        .find_reference(format!("refs/tags/{tag}").as_str())
        .is_ok()
    {
        findings.push(Finding::fail(
            format!("tag {tag}"),
            "already exists; a release tag is never moved",
        ));
    } else {
        findings.push(Finding::pass(format!("tag {tag} is free")));
    }
    findings
}

#[derive(Debug, Deserialize)]
struct WorkflowRuns {
    workflow_runs: Vec<WorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct WorkflowRun {
    name: String,
    status: String,
    conclusion: Option<String>,
    created_at: String,
}

/// Checks that each required workflow passed on `runs`, using the latest run
/// of a workflow (a re-run replaces the failure it retries).
fn workflow_findings(required: &[String], runs: &[WorkflowRun]) -> Vec<Finding> {
    required
        .iter()
        .map(|name| {
            let latest = runs
                .iter()
                .filter(|run| &run.name == name)
                .max_by(|a, b| a.created_at.cmp(&b.created_at));
            match latest {
                None => Finding::fail(format!("workflow {name}"), "has not run on this commit"),
                Some(run) if run.status != "completed" => {
                    Finding::fail(format!("workflow {name}"), format!("is {}", run.status))
                }
                Some(run) if run.conclusion.as_deref() == Some("success") => {
                    Finding::pass(format!("workflow {name} passed"))
                }
                Some(run) => Finding::fail(
                    format!("workflow {name}"),
                    format!(
                        "concluded {}",
                        run.conclusion.as_deref().unwrap_or("unknown")
                    ),
                ),
            }
        })
        .collect()
}

#[cfg(feature = "github")]
async fn check_workflows(root: &Path, release: &ReleaseConfig) -> Vec<Finding> {
    if release.required_workflows.is_empty() {
        return vec![Finding::pass(
            "workflows: release.requiredWorkflows is empty, none required",
        )];
    }
    let Some((owner, repo)) = super::binaries::release_repo(root, release) else {
        return vec![Finding::fail(
            "workflows",
            "cannot tell which GitHub repository to ask; set release.backends.github.repo",
        )];
    };
    let Some(head) = gix::discover(root)
        .ok()
        .and_then(|repo| repo.head_id().ok().map(|id| id.to_string()))
    else {
        return vec![Finding::fail("workflows", "the repository has no commits")];
    };
    match fetch_runs(&owner, &repo, &head).await {
        Ok(runs) => workflow_findings(&release.required_workflows, &runs),
        Err(e) => vec![Finding::fail("workflows", e)],
    }
}

#[cfg(not(feature = "github"))]
async fn check_workflows(_root: &Path, _release: &ReleaseConfig) -> Vec<Finding> {
    vec![Finding::fail(
        "workflows",
        "this cuenv build does not include the GitHub provider",
    )]
}

#[cfg(feature = "github")]
async fn fetch_runs(owner: &str, repo: &str, head: &str) -> Result<Vec<WorkflowRun>, String> {
    let url = format!(
        "https://api.github.com/repos/{owner}/{repo}/actions/runs?head_sha={head}&per_page=100"
    );
    let mut request = reqwest::Client::new()
        .get(&url)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "cuenv-release-check");
    if let Some(token) = ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
    {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("could not read the workflow runs of {head}: {e}"))?;
    response
        .json::<WorkflowRuns>()
        .await
        .map(|runs| runs.workflow_runs)
        .map_err(|e| format!("could not parse the workflow runs of {head}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn run(name: &str, status: &str, conclusion: Option<&str>) -> WorkflowRun {
        WorkflowRun {
            name: name.to_string(),
            status: status.to_string(),
            conclusion: conclusion.map(str::to_string),
            created_at: String::new(),
        }
    }

    fn at(created_at: &str, mut run: WorkflowRun) -> WorkflowRun {
        run.created_at = created_at.to_string();
        run
    }

    fn workspace(version: &str, lock_version: &str, app_lock_version: &str) -> TempDir {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        fs::write(
            root.join("Cargo.toml"),
            format!(
                "[workspace]\nresolver = \"2\"\nmembers = [\"crates/foo\"]\n\n\
                 [workspace.package]\nversion = \"{version}\"\n\n\
                 [workspace.dependencies]\nfoo = {{ path = \"crates/foo\", version = \"{version}\" }}\n\
                 serde = \"1\"\n"
            ),
        )
        .unwrap();
        fs::create_dir_all(root.join("crates/foo")).unwrap();
        fs::write(
            root.join("crates/foo/Cargo.toml"),
            "[package]\nname = \"foo\"\nversion.workspace = true\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.lock"),
            format!(
                "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"{lock_version}\"\n\n\
                 [[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n\
                 source = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
            ),
        )
        .unwrap();
        fs::create_dir_all(root.join("apps/app")).unwrap();
        fs::write(
            root.join("apps/app/Cargo.lock"),
            format!(
                "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"{app_lock_version}\"\n"
            ),
        )
        .unwrap();
        temp
    }

    fn failures(findings: &[Finding]) -> Vec<&Finding> {
        findings.iter().filter(|f| f.problem.is_some()).collect()
    }

    #[test]
    fn consistent_versions_pass() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.3");
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        assert!(failures(&findings).is_empty(), "{findings:?}");
    }

    #[test]
    fn stale_app_lockfile_fails() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.2");
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        let failed = failures(&findings);
        assert_eq!(failed.len(), 1, "{findings:?}");
        assert_eq!(failed[0].subject, "apps/app/Cargo.lock");
        assert!(failed[0].problem.as_ref().unwrap().contains("foo 1.2.2"));
    }

    /// A lockfile of an independent workspace anywhere in the tree, not only
    /// under `apps/`, is held to the release version.
    #[test]
    fn a_stale_lockfile_of_a_nested_tool_workspace_fails() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.3");
        fs::create_dir_all(temp.path().join("tools/fuzz")).unwrap();
        fs::write(
            temp.path().join("tools/fuzz/Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"1.2.0\"\n",
        )
        .unwrap();
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        let failed = failures(&findings);
        assert_eq!(failed.len(), 1, "{findings:?}");
        assert_eq!(failed[0].subject, "tools/fuzz/Cargo.lock");
    }

    #[test]
    fn build_output_and_hidden_directories_are_not_searched_for_lockfiles() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.3");
        for skipped in ["target/debug", ".cache/x", "node_modules/pkg"] {
            fs::create_dir_all(temp.path().join(skipped)).unwrap();
            fs::write(
                temp.path().join(skipped).join("Cargo.lock"),
                "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"0.0.1\"\n",
            )
            .unwrap();
        }
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        assert!(failures(&findings).is_empty(), "{findings:?}");
    }

    #[test]
    fn a_missing_or_empty_root_lockfile_fails() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.3");
        fs::write(temp.path().join("Cargo.lock"), "version = 4\n").unwrap();
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        assert_eq!(failures(&findings)[0].subject, "Cargo.lock", "{findings:?}");

        fs::remove_file(temp.path().join("Cargo.lock")).unwrap();
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        let failed = failures(&findings);
        assert_eq!(failed[0].subject, "Cargo.lock", "{findings:?}");
        assert!(failed[0].problem.as_ref().unwrap().contains("missing"));
    }

    #[test]
    fn stale_root_lockfile_fails() {
        let temp = workspace("1.2.3", "1.2.2", "1.2.3");
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        assert_eq!(failures(&findings)[0].subject, "Cargo.lock");
    }

    #[test]
    fn version_other_than_the_workspace_version_fails_everywhere() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.3");
        let findings = check_versions(temp.path(), "1.2.4").unwrap();
        // The workspace version, the foo dependency and both lockfiles.
        assert_eq!(failures(&findings).len(), 4, "{findings:?}");
    }

    #[test]
    fn stale_workspace_dependency_version_fails() {
        let temp = workspace("1.2.3", "1.2.3", "1.2.3");
        let manifest = temp.path().join("Cargo.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        fs::write(
            &manifest,
            text.replace(
                "path = \"crates/foo\", version = \"1.2.3\"",
                "path = \"crates/foo\", version = \"1.2.2\"",
            ),
        )
        .unwrap();
        let findings = check_versions(temp.path(), "1.2.3").unwrap();
        assert_eq!(
            failures(&findings)[0].subject,
            "[workspace.dependencies] foo"
        );
    }

    #[test]
    fn the_cue_module_must_carry_the_major_version_of_the_release() {
        let temp = TempDir::new().unwrap();
        fs::create_dir_all(temp.path().join("cue.mod")).unwrap();
        let module = |text: &str| {
            let language = "language: version: \"v0.18.0\"\n";
            fs::write(
                temp.path().join("cue.mod/module.cue"),
                format!("{language}{text}"),
            )
            .unwrap();
        };
        let release = |text: &str| -> ReleaseConfig {
            serde_json::from_value(serde_json::json!({
                "backends": {"cue": {}},
                "binary": text
            }))
            .unwrap()
        };
        let release = release("m");

        module("module: \"example.com/m\"\n");
        assert!(
            check_cue_module(temp.path(), &release, "0.95.0")
                .unwrap()
                .problem
                .is_none()
        );
        let wrong = check_cue_module(temp.path(), &release, "1.0.0").unwrap();
        assert!(wrong.problem.unwrap().contains("needs `@v1`"));

        module("module: \"example.com/m@v1\"\n");
        assert!(
            check_cue_module(temp.path(), &release, "1.2.3")
                .unwrap()
                .problem
                .is_none()
        );
        assert!(
            check_cue_module(temp.path(), &release, "0.95.0")
                .unwrap()
                .problem
                .is_some()
        );
    }

    #[test]
    fn release_notes_are_required_only_where_a_project_keeps_them() {
        let temp = TempDir::new().unwrap();
        assert!(check_release_notes(temp.path(), "1.0.0").is_none());

        fs::create_dir_all(temp.path().join("docs/releases")).unwrap();
        let missing = check_release_notes(temp.path(), "1.0.0").unwrap();
        assert!(missing.problem.is_some());

        fs::write(temp.path().join("docs/releases/1.0.0.md"), "notes").unwrap();
        assert!(
            check_release_notes(temp.path(), "1.0.0")
                .unwrap()
                .problem
                .is_none()
        );
    }

    #[test]
    fn the_stable_fixtures_baseline_must_be_the_release_being_tagged() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        assert_eq!(check_stability_baseline(root, "1.0.0").len(), 0);

        fs::create_dir_all(root.join("tests/schema-compat/testdata/stable/tasks")).unwrap();
        assert!(
            check_stability_baseline(root, "1.0.0")[0].problem.is_some(),
            "no baseline"
        );

        fs::create_dir_all(root.join("tests/schema-compat/testdata/released/0.9.0")).unwrap();
        let stale = check_stability_baseline(root, "1.0.0");
        assert!(stale[0].problem.as_deref().unwrap().contains("is 0.9.0"));

        fs::rename(
            root.join("tests/schema-compat/testdata/released/0.9.0"),
            root.join("tests/schema-compat/testdata/released/1.0.0"),
        )
        .unwrap();
        assert!(check_stability_baseline(root, "1.0.0")[0].problem.is_none());

        fs::create_dir_all(root.join("docs/releases")).unwrap();
        fs::write(
            root.join("docs/releases/unreleased.md"),
            "## Deprecations\n",
        )
        .unwrap();
        let findings = check_stability_baseline(root, "1.0.0");
        assert_eq!(findings.len(), 2);
        assert!(findings[1].problem.is_some());
    }

    #[test]
    fn workflows_use_the_latest_run_of_each() {
        let runs = vec![
            at(
                "2026-12-06T10:00:00Z",
                run("ci", "completed", Some("failure")),
            ),
            at(
                "2026-12-06T10:30:00Z",
                run("ci", "completed", Some("success")),
            ),
            at(
                "2026-12-06T10:00:00Z",
                run("darwin", "completed", Some("failure")),
            ),
            at("2026-12-06T10:00:00Z", run("arm", "in_progress", None)),
        ];
        let required: Vec<String> = ["ci", "darwin", "arm", "missing"]
            .iter()
            .map(ToString::to_string)
            .collect();
        let findings = workflow_findings(&required, &runs);
        let outcome: Vec<bool> = findings.iter().map(|f| f.problem.is_none()).collect();
        assert_eq!(outcome, [true, false, false, false]);
        assert_eq!(findings[1].problem.as_deref(), Some("concluded failure"));
        assert_eq!(findings[2].problem.as_deref(), Some("is in_progress"));
        assert_eq!(
            findings[3].problem.as_deref(),
            Some("has not run on this commit")
        );
    }

    #[test]
    fn report_renders_failures_and_passes() {
        let report = ReleaseCheckReport {
            version: "1.0.0".to_string(),
            findings: vec![Finding::pass("a"), Finding::fail("b", "broken")],
        };
        assert!(!report.passed());
        let text = report.render();
        assert!(text.contains("ok    a"));
        assert!(text.contains("FAIL  b: broken"));
    }
}
