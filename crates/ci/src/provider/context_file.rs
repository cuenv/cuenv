//! Generic file-backed CI provider (`--context-file`).
//!
//! Reads a provider-neutral JSON context document describing the commit, ref,
//! and base comparison policy, validates the checked-out git repository in
//! process with `gix`, and performs no remote provider API calls.

use super::git::{Checkout, Since};
use super::{CIProvider, ChangedFiles, NoBase};
use crate::context::CIContext;
use crate::report::{CheckHandle, PipelineReport};
use async_trait::async_trait;
use cuenv_core::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Supported context file schema version.
pub const CONTEXT_FILE_VERSION: &str = "1";

/// How `HEAD` is compared against a base commit SHA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseCompareMode {
    /// Compare `base..HEAD` directly (`Since::Revision`).
    Revision,
    /// Compare `merge-base(base, HEAD)..HEAD` (`Since::MergeBaseWith`).
    MergeBase,
}

/// Policy when a base commit SHA cannot be resolved or compared in the checkout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvableBasePolicy {
    /// Fail the run with an error (default).
    #[default]
    Fail,
    /// Fall back to running the full pipeline with a `NoBase` explanation.
    FullRun,
}

/// Checkout cleanliness requirement derived from `checkout.require_clean`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckoutCleanliness {
    RequireClean,
    AllowDirty,
}

/// Deserialized JSON representation of a `--context-file` document.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextFileDocument {
    version: String,
    provider: String,
    event: String,
    ref_name: String,
    sha: String,
    base: ContextBaseSpec,
    #[serde(default)]
    checkout: CheckoutSpec,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

/// Base comparison specification inside a context file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ContextBaseSpec {
    Sha {
        sha: String,
        mode: BaseCompareMode,
        #[serde(default)]
        ref_name: Option<String>,
        #[serde(default)]
        on_unresolvable: UnresolvableBasePolicy,
    },
    NoBase {
        reason: String,
    },
}

/// Checkout verification options inside a context file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckoutSpec {
    #[serde(default = "default_require_clean")]
    require_clean: bool,
}

impl Default for CheckoutSpec {
    fn default() -> Self {
        Self {
            require_clean: default_require_clean(),
        }
    }
}

const fn default_require_clean() -> bool {
    true
}

/// Provider-neutral CI provider backed by an explicit JSON context file.
///
/// Never auto-detected via environment variables; only selected when the
/// caller explicitly passes `--context-file <PATH>`.
#[derive(Debug, Clone)]
pub struct ContextFileProvider {
    context: CIContext,
    base: ContextBaseSpec,
    cleanliness: CheckoutCleanliness,
    checkout_dir: Option<PathBuf>,
}

impl ContextFileProvider {
    /// Load and validate a context file from disk.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, is not valid JSON matching
    /// the context file schema, or fails semantic validation.
    pub fn from_path(path: &Path) -> Result<Self> {
        let contents = std::fs::read_to_string(path).map_err(|err| {
            cuenv_core::Error::io_with_path("read CI context file", path.to_path_buf(), err)
        })?;
        Self::from_json_str(&contents).map_err(|err| {
            cuenv_core::Error::configuration(format!(
                "Invalid CI context file '{}': {err}",
                path.display()
            ))
        })
    }

    /// Parse and validate a context file from a JSON string.
    ///
    /// # Errors
    ///
    /// Returns an error if JSON decoding fails (including unknown fields) or
    /// any field violates validation rules.
    pub fn from_json_str(contents: &str) -> Result<Self> {
        let doc: ContextFileDocument = serde_json::from_str(contents).map_err(|err| {
            cuenv_core::Error::configuration(format!("Failed to parse context file JSON: {err}"))
        })?;
        Self::from_document(doc)
    }

    /// Override the directory used to discover the git checkout (primarily for tests).
    #[must_use]
    pub fn with_checkout_dir(mut self, dir: PathBuf) -> Self {
        self.checkout_dir = Some(dir);
        self
    }

    fn from_document(doc: ContextFileDocument) -> Result<Self> {
        if doc.version != CONTEXT_FILE_VERSION {
            return Err(cuenv_core::Error::configuration(format!(
                "Unsupported context file version '{}': expected '{CONTEXT_FILE_VERSION}'",
                doc.version
            )));
        }

        validate_non_empty_not_current("provider", &doc.provider)?;
        validate_non_empty("event", &doc.event)?;
        validate_non_empty_not_current("ref_name", &doc.ref_name)?;
        validate_commit_sha("sha", &doc.sha)?;

        let (base_ref, base_sha) = match &doc.base {
            ContextBaseSpec::Sha { sha, ref_name, .. } => {
                validate_commit_sha("base.sha", sha)?;
                if let Some(base_ref_name) = ref_name {
                    validate_non_empty_not_current("base.ref_name", base_ref_name)?;
                }
                (ref_name.clone(), Some(sha.clone()))
            }
            ContextBaseSpec::NoBase { reason } => {
                validate_non_empty("base.reason", reason)?;
                (None, None)
            }
        };

        let cleanliness = if doc.checkout.require_clean {
            CheckoutCleanliness::RequireClean
        } else {
            CheckoutCleanliness::AllowDirty
        };

        Ok(Self {
            context: CIContext {
                provider: doc.provider,
                event: doc.event,
                ref_name: doc.ref_name,
                base_ref,
                base_sha,
                sha: doc.sha,
                metadata: doc.metadata,
            },
            base: doc.base,
            cleanliness,
            checkout_dir: None,
        })
    }

    fn discover_checkout(&self) -> Result<Checkout> {
        let found = match &self.checkout_dir {
            Some(dir) => Checkout::around(dir),
            None => Checkout::discover(),
        };
        found.ok_or_else(|| {
            cuenv_core::Error::configuration(
                "Context file provider requires a git checkout, but this directory is not inside a git repository",
            )
        })
    }
}

fn validate_non_empty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(cuenv_core::Error::configuration(format!(
            "Context file field '{field}' must be a non-empty string"
        )));
    }
    Ok(())
}

fn validate_non_empty_not_current(field: &str, value: &str) -> Result<()> {
    validate_non_empty(field, value)?;
    if value.trim().eq_ignore_ascii_case("current") {
        return Err(cuenv_core::Error::configuration(format!(
            "Context file field '{field}' must not be the placeholder value 'current'"
        )));
    }
    Ok(())
}

fn validate_commit_sha(field: &str, value: &str) -> Result<()> {
    let valid_len = value.len() == 40 || value.len() == 64;
    let valid_hex = value
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
    let non_zero = !value.bytes().all(|b| b == b'0');

    if !(valid_len && valid_hex && non_zero) {
        return Err(cuenv_core::Error::configuration(format!(
            "Context file field '{field}' must be a full non-zero lowercase hex commit SHA (40 or 64 characters), got '{value}'"
        )));
    }
    Ok(())
}

#[async_trait]
impl CIProvider for ContextFileProvider {
    /// Never auto-detected from environment variables.
    fn detect() -> Option<Self> {
        None
    }

    fn context(&self) -> &CIContext {
        &self.context
    }

    async fn changed_files(&self) -> Result<ChangedFiles> {
        let checkout = self.discover_checkout()?;

        if !checkout.head_is(&self.context.sha) {
            let actual = checkout
                .head_sha()
                .unwrap_or_else(|| "<unborn or unreadable HEAD>".to_string());
            return Err(cuenv_core::Error::configuration(format!(
                "Context file SHA mismatch: expected HEAD '{}', but checkout is at '{}'",
                self.context.sha, actual
            )));
        }

        if self.cleanliness == CheckoutCleanliness::RequireClean {
            let uncommitted = checkout.uncommitted().map_err(|err| {
                cuenv_core::Error::execution(format!(
                    "Could not inspect checkout cleanliness: {err}"
                ))
            })?;
            if !uncommitted.is_empty() {
                let sample: Vec<String> = uncommitted
                    .iter()
                    .take(5)
                    .map(|p| p.display().to_string())
                    .collect();
                let suffix = if uncommitted.len() > sample.len() {
                    format!(" (and {} more)", uncommitted.len() - sample.len())
                } else {
                    String::new()
                };
                return Err(cuenv_core::Error::configuration(format!(
                    "Checkout is dirty (checkout.require_clean is true); uncommitted tracked files: {}{suffix}",
                    sample.join(", ")
                )));
            }
        }

        match &self.base {
            ContextBaseSpec::NoBase { reason } => Ok(ChangedFiles::NoBase(NoBase::new(reason))),
            ContextBaseSpec::Sha {
                sha,
                mode,
                on_unresolvable,
                ..
            } => {
                let since = match mode {
                    BaseCompareMode::Revision => Since::Revision(sha),
                    BaseCompareMode::MergeBase => Since::MergeBaseWith(sha),
                };
                match checkout.compare(since) {
                    Ok(files) => Ok(ChangedFiles::Compared(files)),
                    Err(err) => match on_unresolvable {
                        UnresolvableBasePolicy::Fail => Err(cuenv_core::Error::configuration(
                            format!("Context file base '{sha}' could not be resolved: {err}"),
                        )),
                        UnresolvableBasePolicy::FullRun => Ok(ChangedFiles::NoBase(NoBase::new(
                            format!("base {sha} could not be resolved: {err}"),
                        ))),
                    },
                }
            }
        }
    }

    async fn create_check(&self, _name: &str) -> Result<CheckHandle> {
        Ok(CheckHandle {
            id: format!("context-file:{}", self.context.provider),
        })
    }

    async fn update_check(&self, _handle: &CheckHandle, _summary: &str) -> Result<()> {
        Ok(())
    }

    async fn complete_check(&self, _handle: &CheckHandle, _report: &PipelineReport) -> Result<()> {
        Ok(())
    }

    async fn upload_report(&self, _report: &PipelineReport) -> Result<Option<String>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;
    use std::fs;
    use tempfile::TempDir;

    type TestResult<T = ()> = std::result::Result<T, Box<dyn Error>>;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SHA_256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn init_repo(path: &Path) -> TestResult {
        gix::init(path)?;
        fs::write(path.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        let config_path = path.join(".git/config");
        let mut config = fs::read_to_string(&config_path)?;
        config.push_str("[user]\n\tname = Cuenv Test\n\temail = test@example.com\n");
        fs::write(config_path, config)?;
        Ok(())
    }

    fn commit_tree(path: &Path, message: &str) -> TestResult<String> {
        let repo = gix::open(path)?;
        let mut editor = repo.edit_tree(repo.empty_tree().id)?;
        for entry in fs::read_dir(path)? {
            let entry_path = entry?.path();
            if entry_path.ends_with(".git") || entry_path.is_dir() {
                continue;
            }
            let name = entry_path
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .ok_or("non-utf8 filename")?;
            let blob = repo.write_blob(fs::read(&entry_path)?)?;
            editor.upsert(name, gix::object::tree::EntryKind::Blob, blob)?;
        }
        let tree = editor.write()?;
        let parents = repo.head_id().ok().map(gix::Id::detach);
        let commit = repo.commit("HEAD", message, tree, parents)?;
        let index = repo.index_from_tree(&tree)?;
        index.write_to(
            fs::File::create(index.path())?,
            gix::index::write::Options::default(),
        )?;
        Ok(commit.to_string())
    }

    #[test]
    fn detect_always_returns_none() {
        assert!(ContextFileProvider::detect().is_none());
    }

    #[test]
    fn parses_valid_sha_and_sha256_context_documents() -> TestResult {
        let json = serde_json::json!({
            "version": "1",
            "provider": "external-runner",
            "event": "pull_request",
            "ref_name": "refs/heads/feature",
            "sha": SHA_A,
            "base": {
                "kind": "sha",
                "sha": SHA_B,
                "mode": "merge_base",
                "ref_name": "refs/heads/main"
            },
            "metadata": {
                "run_id": "run-42",
                "attempt": "1"
            }
        })
        .to_string();

        let provider = ContextFileProvider::from_json_str(&json)?;
        let ctx = provider.context();
        assert_eq!(ctx.provider, "external-runner");
        assert_eq!(ctx.event, "pull_request");
        assert_eq!(ctx.ref_name, "refs/heads/feature");
        assert_eq!(ctx.base_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(ctx.base_sha.as_deref(), Some(SHA_B));
        assert_eq!(ctx.sha, SHA_A);
        assert_eq!(
            ctx.metadata.get("run_id").map(String::as_str),
            Some("run-42")
        );
        assert_eq!(provider.cleanliness, CheckoutCleanliness::RequireClean);

        let json_256 = serde_json::json!({
            "version": "1",
            "provider": "sha256-runner",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": SHA_256,
            "base": {
                "kind": "no_base",
                "reason": "initial branch build"
            },
            "checkout": { "require_clean": false }
        })
        .to_string();

        let provider_256 = ContextFileProvider::from_json_str(&json_256)?;
        assert_eq!(provider_256.context().sha, SHA_256);
        assert_eq!(provider_256.context().base_sha, None);
        assert_eq!(provider_256.cleanliness, CheckoutCleanliness::AllowDirty);
        Ok(())
    }

    #[test]
    fn rejects_invalid_version_unknown_fields_and_invalid_values() {
        let cases = [
            // Wrong version
            serde_json::json!({
                "version": "2",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "manual" }
            }),
            // Unknown top-level field
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "manual" },
                "extra": true
            }),
            // Unknown field inside base
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "manual", "bogus": 1 }
            }),
            // Unknown field inside checkout
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "manual" },
                "checkout": { "require_clean": true, "extra": 1 }
            }),
            // Provider is "current"
            serde_json::json!({
                "version": "1",
                "provider": "current",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "manual" }
            }),
            // ref_name is "current"
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "current",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "manual" }
            }),
            // Short SHA
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": "abc1234",
                "base": { "kind": "no_base", "reason": "manual" }
            }),
            // Uppercase SHA
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "base": { "kind": "no_base", "reason": "manual" }
            }),
            // All-zero SHA
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": "0000000000000000000000000000000000000000",
                "base": { "kind": "no_base", "reason": "manual" }
            }),
            // Empty no_base reason
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "no_base", "reason": "   " }
            }),
            // Invalid base SHA
            serde_json::json!({
                "version": "1",
                "provider": "ci",
                "event": "push",
                "ref_name": "refs/heads/main",
                "sha": SHA_A,
                "base": { "kind": "sha", "sha": "current", "mode": "revision" }
            }),
        ];

        for case in cases {
            let err = ContextFileProvider::from_json_str(&case.to_string());
            assert!(err.is_err(), "expected validation failure for {case}");
        }
    }

    #[tokio::test]
    async fn changed_files_verifies_head_cleanliness_and_base_policies() -> TestResult {
        let temp = TempDir::new()?;
        init_repo(temp.path())?;
        fs::write(temp.path().join("a.txt"), "v1")?;
        let base_sha = commit_tree(temp.path(), "initial")?;
        fs::write(temp.path().join("b.txt"), "v2")?;
        let head_sha = commit_tree(temp.path(), "second")?;

        // Valid comparison
        let doc = serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": head_sha,
            "base": {
                "kind": "sha",
                "sha": base_sha,
                "mode": "revision"
            }
        })
        .to_string();
        let provider =
            ContextFileProvider::from_json_str(&doc)?.with_checkout_dir(temp.path().to_path_buf());
        let changed = provider.changed_files().await?;
        assert_eq!(
            changed,
            ChangedFiles::Compared(vec![PathBuf::from("b.txt")])
        );

        // SHA mismatch fails with expected and actual HEAD
        let bad_sha_doc = serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": SHA_A,
            "base": { "kind": "no_base", "reason": "manual" }
        })
        .to_string();
        let mismatch = ContextFileProvider::from_json_str(&bad_sha_doc)?
            .with_checkout_dir(temp.path().to_path_buf())
            .changed_files()
            .await;
        let Err(err) = mismatch else {
            return Err("expected SHA mismatch error".into());
        };
        let msg = err.to_string();
        assert!(msg.contains(SHA_A), "{msg}");
        assert!(msg.contains(&head_sha), "{msg}");

        // Unresolvable base with Fail returns Err
        let unresolvable_fail = serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": head_sha,
            "base": {
                "kind": "sha",
                "sha": SHA_B,
                "mode": "revision",
                "on_unresolvable": "fail"
            }
        })
        .to_string();
        let fail_res = ContextFileProvider::from_json_str(&unresolvable_fail)?
            .with_checkout_dir(temp.path().to_path_buf())
            .changed_files()
            .await;
        assert!(fail_res.is_err());

        // Unresolvable base with FullRun returns NoBase
        let unresolvable_full = serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": head_sha,
            "base": {
                "kind": "sha",
                "sha": SHA_B,
                "mode": "revision",
                "on_unresolvable": "full_run"
            }
        })
        .to_string();
        let full_res = ContextFileProvider::from_json_str(&unresolvable_full)?
            .with_checkout_dir(temp.path().to_path_buf())
            .changed_files()
            .await?;
        let ChangedFiles::NoBase(why) = full_res else {
            return Err(format!("expected NoBase, got {full_res:?}").into());
        };
        assert!(
            why.reason()
                .starts_with(&format!("base {SHA_B} could not be resolved:")),
            "{}",
            why.reason()
        );

        // Dirty worktree rejected when require_clean is true, ignored in changed_files when false
        fs::write(temp.path().join("a.txt"), "dirty")?;
        let dirty_rejected = ContextFileProvider::from_json_str(&doc)?
            .with_checkout_dir(temp.path().to_path_buf())
            .changed_files()
            .await;
        assert!(dirty_rejected.is_err());

        let allow_dirty_doc = serde_json::json!({
            "version": "1",
            "provider": "external",
            "event": "push",
            "ref_name": "refs/heads/main",
            "sha": head_sha,
            "base": {
                "kind": "sha",
                "sha": base_sha,
                "mode": "revision"
            },
            "checkout": { "require_clean": false }
        })
        .to_string();
        let dirty_allowed = ContextFileProvider::from_json_str(&allow_dirty_doc)?
            .with_checkout_dir(temp.path().to_path_buf())
            .changed_files()
            .await?;
        // Uncommitted edit to a.txt must NOT appear in changed_files
        assert_eq!(
            dirty_allowed,
            ChangedFiles::Compared(vec![PathBuf::from("b.txt")])
        );
        Ok(())
    }
}
