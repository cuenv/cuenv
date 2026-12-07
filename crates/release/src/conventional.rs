//! Conventional commit parsing and analysis.
//!
//! This module uses the `git-conventional` crate to parse commit messages
//! following the Conventional Commits specification, and `gix` for git
//! repository access.

use crate::changeset::BumpType;
use crate::config::TagType;
use crate::error::{Error, Result};
use gix::bstr::ByteSlice;
use gix::traverse::commit::simple::CommitTimeOrder;
use semver::Version as SemverVersion;
use std::cmp::Ordering;
use std::path::Path;

/// A parsed conventional commit with version bump information.
#[derive(Debug, Clone)]
pub struct ConventionalCommit {
    /// The commit type (feat, fix, chore, etc.)
    pub commit_type: String,
    /// Optional scope
    pub scope: Option<String>,
    /// Whether this is a breaking change
    pub breaking: bool,
    /// The commit description (first line after type)
    pub description: String,
    /// Optional commit body
    pub body: Option<String>,
    /// The full commit hash
    pub hash: String,
}

impl ConventionalCommit {
    /// Determine the bump type for this commit.
    #[must_use]
    pub fn bump_type(&self) -> BumpType {
        if self.breaking {
            return BumpType::Major;
        }

        match self.commit_type.as_str() {
            "feat" => BumpType::Minor,
            "fix" | "perf" => BumpType::Patch,
            _ => BumpType::None,
        }
    }
}

/// Parser for conventional commits from a git repository.
pub struct CommitParser;

/// The tag that bounds a conventional-commit walk.
#[derive(Clone, Copy, Default)]
pub struct TagSelection<'tags> {
    /// An explicit boundary; auto-detect the latest matching tag when absent.
    pub since_tag: Option<&'tags str>,
    /// Prefix used to find a boundary when no explicit tag is given.
    pub tag_prefix: &'tags str,
    /// Kind of version tag to select.
    pub tag_type: TagType,
}

/// Which version tags a repository has; see [`CommitParser::tag_presence`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TagPresence {
    /// The named tag exists.
    pub has_tag: bool,
    /// Some version tag of the configured kind exists.
    pub has_any_version_tag: bool,
}

impl CommitParser {
    /// Parse all conventional commits since the given tag.
    ///
    /// If `since_tag` is `None`, auto-detects the latest tag matching the
    /// configured `tag_prefix` and `tag_type`.
    ///
    /// # Errors
    ///
    /// Returns an error if the repository cannot be opened or commits cannot be read.
    pub fn parse_since_tag(
        root: &Path,
        selection: TagSelection<'_>,
    ) -> Result<Vec<ConventionalCommit>> {
        // Use gix::open which handles worktree discovery internally
        let repo =
            gix::open(root).map_err(|e| Error::git(format!("Failed to open repository: {e}")))?;

        // Get HEAD reference
        let head = repo
            .head_id()
            .map_err(|e| Error::git(format!("Failed to get HEAD: {e}")))?;

        // Set up revision walk
        let mut walk = repo
            .rev_walk([head])
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                CommitTimeOrder::NewestFirst,
            ))
            .all()
            .map_err(|e| Error::git(format!("Failed to create rev walk: {e}")))?;
        let boundary_oid = resolve_boundary_oid(&repo, selection)?;

        let mut commits = Vec::new();

        for info in walk.by_ref() {
            let info = info.map_err(|e| Error::git(format!("Failed to walk commits: {e}")))?;
            let oid = info.id;

            // Stop if we hit the boundary tag
            if let Some(boundary) = boundary_oid
                && oid == boundary
            {
                break;
            }

            // Get the commit object
            let commit = repo
                .find_commit(oid)
                .map_err(|e| Error::git(format!("Failed to find commit: {e}")))?;

            let message = commit.message_raw_sloppy().to_string();
            let hash = oid.to_string();

            if let Some(commit) = parse_conventional_message(&message, hash) {
                commits.push(commit);
            }
        }

        Ok(commits)
    }

    /// Whether the repository has a tag by this name, and whether it has any
    /// version tags of the configured kind at all.
    ///
    /// # Errors
    ///
    /// Returns an error if the repository cannot be opened.
    pub fn tag_presence(
        root: &Path,
        tag: &str,
        selection: TagSelection<'_>,
    ) -> Result<TagPresence> {
        let repo =
            gix::open(root).map_err(|e| Error::git(format!("Failed to open repository: {e}")))?;
        Ok(TagPresence {
            has_tag: find_tag_oid(&repo, tag).is_some(),
            has_any_version_tag: !list_tags_for_config(
                &repo,
                selection.tag_prefix,
                selection.tag_type,
            )
            .is_empty(),
        })
    }

    /// Calculate the aggregate bump type from a list of commits.
    ///
    /// Returns the highest bump type among all commits.
    #[must_use]
    pub fn aggregate_bump(commits: &[ConventionalCommit]) -> BumpType {
        commits
            .iter()
            .map(ConventionalCommit::bump_type)
            .fold(BumpType::None, std::cmp::max)
    }

    /// Generate a summary of commits grouped by type.
    #[must_use]
    pub fn summarize(commits: &[ConventionalCommit]) -> String {
        let mut features = Vec::new();
        let mut fixes = Vec::new();
        let mut breaking = Vec::new();

        for commit in commits {
            let desc = commit.scope.as_ref().map_or_else(
                || commit.description.clone(),
                |scope| format!("**{scope}**: {}", commit.description),
            );

            if commit.breaking {
                breaking.push(desc.clone());
            }

            match commit.commit_type.as_str() {
                "feat" => features.push(desc),
                "fix" | "perf" => fixes.push(desc),
                // chore, docs, style, refactor, test, ci - not included in release summaries
                _ => {}
            }
        }

        let mut summary = String::new();

        if !breaking.is_empty() {
            summary.push_str("### Breaking Changes\n\n");
            for item in &breaking {
                summary.push_str("- ");
                summary.push_str(item);
                summary.push('\n');
            }
            summary.push('\n');
        }

        if !features.is_empty() {
            summary.push_str("### Features\n\n");
            for item in &features {
                summary.push_str("- ");
                summary.push_str(item);
                summary.push('\n');
            }
            summary.push('\n');
        }

        if !fixes.is_empty() {
            summary.push_str("### Bug Fixes\n\n");
            for item in &fixes {
                summary.push_str("- ");
                summary.push_str(item);
                summary.push('\n');
            }
            summary.push('\n');
        }

        summary
    }
}

fn resolve_boundary_oid(
    repo: &gix::Repository,
    selection: TagSelection<'_>,
) -> Result<Option<gix::ObjectId>> {
    if let Some(tag) = selection.since_tag {
        return find_tag_oid(repo, tag)
            .or_else(|| resolve_commit(repo, tag))
            .map(Some)
            .ok_or_else(|| tag_not_found(repo, selection, tag));
    }

    let tags = list_tags_for_config(repo, selection.tag_prefix, selection.tag_type);
    Ok(tags.first().and_then(|tag| find_tag_oid(repo, tag)))
}

fn tag_not_found(repo: &gix::Repository, selection: TagSelection<'_>, tag: &str) -> Error {
    let suggestion = tag_suggestion(repo, selection, tag);
    Error::git(format!("Tag '{tag}' not found in repository{suggestion}"))
}

fn tag_suggestion(repo: &gix::Repository, selection: TagSelection<'_>, tag: &str) -> String {
    let available_tags = list_tags_for_config(repo, selection.tag_prefix, selection.tag_type);
    if available_tags.is_empty() {
        return String::new();
    }

    let similar: Vec<_> = available_tags
        .iter()
        .filter(|candidate| {
            candidate.contains(tag)
                || tag.contains(candidate.as_str())
                || levenshtein_distance(candidate, tag) <= 3
        })
        .take(3)
        .collect();

    if similar.is_empty() {
        format!(
            ". Available tags: {}",
            available_tags
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        format!(
            ". Did you mean: {}?",
            similar
                .iter()
                .map(|tag| tag.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn parse_conventional_message(message: &str, hash: String) -> Option<ConventionalCommit> {
    let parsed = git_conventional::Commit::parse(message).ok()?;

    Some(ConventionalCommit {
        commit_type: parsed.type_().as_str().to_string(),
        scope: parsed.scope().map(|scope| scope.as_str().to_string()),
        breaking: parsed.breaking(),
        description: parsed.description().to_string(),
        body: parsed.body().map(str::to_string),
        hash,
    })
}

/// Resolves any revision the repository understands, such as `HEAD~1`, a
/// branch or a commit hash, to the commit it names.
fn resolve_commit(repo: &gix::Repository, revision: &str) -> Option<gix::ObjectId> {
    let id = repo.rev_parse_single(revision).ok()?;
    let commit = id.object().ok()?.peel_to_commit().ok()?;
    Some(commit.id)
}

/// Find the OID for a given tag name.
fn find_tag_oid(repo: &gix::Repository, tag_name: &str) -> Option<gix::ObjectId> {
    // Try various tag formats
    let tag_refs = [
        format!("refs/tags/{tag_name}"),
        format!("refs/tags/v{tag_name}"),
        tag_name.to_string(),
    ];

    for tag_ref in &tag_refs {
        if let Ok(reference) = repo.find_reference(tag_ref.as_str())
            && let Ok(id) = reference.into_fully_peeled_id()
        {
            return Some(id.detach());
        }
    }

    None
}

/// A comparable version that can be either semver or calver.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ComparableVersion {
    Semver(SemverVersion),
    Calver(Vec<u32>), // e.g., [2024, 12, 23] or [2024, 12]
}

impl Ord for ComparableVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Semver(a), Self::Semver(b)) => a.cmp(b),
            (Self::Calver(a), Self::Calver(b)) => a.cmp(b),
            // Different types shouldn't happen in practice
            _ => Ordering::Equal,
        }
    }
}

impl PartialOrd for ComparableVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parse a calver version string (e.g., "2024.12.23" or "24.04").
fn parse_calver(s: &str) -> Option<Vec<u32>> {
    let parts: std::result::Result<Vec<u32>, _> = s.split('.').map(str::parse).collect();
    let parts = parts.ok()?;
    // CalVer needs at least 2 parts (year.month or similar)
    if parts.len() >= 2 { Some(parts) } else { None }
}

/// Extract version from a tag if it matches the prefix and tag type.
fn extract_version(tag: &str, prefix: &str, tag_type: TagType) -> Option<ComparableVersion> {
    let version_str = tag.strip_prefix(prefix)?;
    match tag_type {
        TagType::Semver => SemverVersion::parse(version_str)
            .ok()
            .map(ComparableVersion::Semver),
        TagType::Calver => parse_calver(version_str).map(ComparableVersion::Calver),
    }
}

/// List all tags matching the prefix and type, sorted by version (newest first).
fn list_tags_for_config(repo: &gix::Repository, prefix: &str, tag_type: TagType) -> Vec<String> {
    let mut tags_with_versions: Vec<(String, ComparableVersion)> = Vec::new();

    if let Ok(refs) = repo.references()
        && let Ok(tag_refs) = refs.tags()
    {
        for tag_ref in tag_refs.flatten() {
            if let Ok(name) = tag_ref.name().as_bstr().to_str() {
                // Strip "refs/tags/" prefix
                let tag_name = name.strip_prefix("refs/tags/").unwrap_or(name);

                if let Some(version) = extract_version(tag_name, prefix, tag_type) {
                    tags_with_versions.push((tag_name.to_string(), version));
                }
            }
        }
    }

    // Sort by version (most recent first)
    tags_with_versions.sort_by(|a, b| b.1.cmp(&a.1));
    tags_with_versions
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// Calculate Levenshtein distance between two strings.
/// Used for fuzzy matching tag suggestions.
fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let a_len = a_chars.len();
    let b_len = b_chars.len();

    if a_len == 0 {
        return b_len;
    }
    if b_len == 0 {
        return a_len;
    }

    let mut matrix = vec![vec![0; b_len + 1]; a_len + 1];

    for (i, row) in matrix.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, val) in matrix[0].iter_mut().enumerate() {
        *val = j;
    }

    for i in 1..=a_len {
        for j in 1..=b_len {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            matrix[i][j] = std::cmp::min(
                std::cmp::min(matrix[i - 1][j] + 1, matrix[i][j - 1] + 1),
                matrix[i - 1][j - 1] + cost,
            );
        }
    }

    matrix[a_len][b_len]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bump_type_feat() {
        let commit = ConventionalCommit {
            commit_type: "feat".to_string(),
            scope: None,
            breaking: false,
            description: "add feature".to_string(),
            body: None,
            hash: "abc123".to_string(),
        };
        assert_eq!(commit.bump_type(), BumpType::Minor);
    }

    #[test]
    fn test_bump_type_fix() {
        let commit = ConventionalCommit {
            commit_type: "fix".to_string(),
            scope: None,
            breaking: false,
            description: "fix bug".to_string(),
            body: None,
            hash: "abc123".to_string(),
        };
        assert_eq!(commit.bump_type(), BumpType::Patch);
    }

    #[test]
    fn test_bump_type_breaking() {
        let commit = ConventionalCommit {
            commit_type: "feat".to_string(),
            scope: None,
            breaking: true,
            description: "breaking change".to_string(),
            body: None,
            hash: "abc123".to_string(),
        };
        assert_eq!(commit.bump_type(), BumpType::Major);
    }

    #[test]
    fn test_bump_type_chore() {
        let commit = ConventionalCommit {
            commit_type: "chore".to_string(),
            scope: None,
            breaking: false,
            description: "update deps".to_string(),
            body: None,
            hash: "abc123".to_string(),
        };
        assert_eq!(commit.bump_type(), BumpType::None);
    }

    #[test]
    fn test_aggregate_bump() {
        let commits = vec![
            ConventionalCommit {
                commit_type: "fix".to_string(),
                scope: None,
                breaking: false,
                description: "fix".to_string(),
                body: None,
                hash: "1".to_string(),
            },
            ConventionalCommit {
                commit_type: "feat".to_string(),
                scope: None,
                breaking: false,
                description: "feat".to_string(),
                body: None,
                hash: "2".to_string(),
            },
        ];
        assert_eq!(CommitParser::aggregate_bump(&commits), BumpType::Minor);
    }

    #[test]
    fn test_summarize() {
        let commits = vec![
            ConventionalCommit {
                commit_type: "feat".to_string(),
                scope: Some("api".to_string()),
                breaking: false,
                description: "add endpoint".to_string(),
                body: None,
                hash: "1".to_string(),
            },
            ConventionalCommit {
                commit_type: "fix".to_string(),
                scope: None,
                breaking: false,
                description: "fix crash".to_string(),
                body: None,
                hash: "2".to_string(),
            },
        ];

        let summary = CommitParser::summarize(&commits);
        assert!(summary.contains("### Features"));
        assert!(summary.contains("**api**: add endpoint"));
        assert!(summary.contains("### Bug Fixes"));
        assert!(summary.contains("fix crash"));
    }

    #[test]
    fn test_levenshtein_distance_identical() {
        assert_eq!(levenshtein_distance("hello", "hello"), 0);
    }

    #[test]
    fn test_levenshtein_distance_single_edit() {
        assert_eq!(levenshtein_distance("hello", "hallo"), 1);
        assert_eq!(levenshtein_distance("v1.0.0", "v1.0.1"), 1);
    }

    #[test]
    fn test_levenshtein_distance_prefix() {
        assert_eq!(levenshtein_distance("v1.0.0", "1.0.0"), 1);
    }

    #[test]
    fn test_levenshtein_distance_empty() {
        assert_eq!(levenshtein_distance("", "hello"), 5);
        assert_eq!(levenshtein_distance("hello", ""), 5);
        assert_eq!(levenshtein_distance("", ""), 0);
    }

    /// Creates a repository whose history is `messages`, oldest first, and
    /// returns it with the id of each commit.
    fn repository_with(
        dir: &std::path::Path,
        messages: &[&str],
    ) -> (gix::Repository, Vec<gix::ObjectId>) {
        let repo = gix::init(dir).unwrap();
        let signature = gix::actor::SignatureRef {
            name: "Test".into(),
            email: "test@example.com".into(),
            time: "1700000000 +0000",
        };
        let tree = repo.empty_tree().id;
        let mut ids: Vec<gix::ObjectId> = Vec::new();
        for message in messages {
            let parents = ids.last().copied();
            let id = repo
                .commit_as(signature, signature, "HEAD", *message, tree, parents)
                .unwrap()
                .detach();
            ids.push(id);
        }
        (repo, ids)
    }

    fn descriptions(commits: &[ConventionalCommit]) -> Vec<&str> {
        commits.iter().map(|c| c.description.as_str()).collect()
    }

    #[test]
    fn since_accepts_a_tag_a_commit_and_a_relative_revision() {
        let temp = tempfile::TempDir::new().unwrap();
        let (repo, ids) = repository_with(
            temp.path(),
            &["feat: one", "fix: two", "feat: three", "fix: four"],
        );
        repo.tag_reference("1.0.0", ids[1], gix::refs::transaction::PreviousValue::Any)
            .unwrap();

        let since = |boundary: &str| {
            CommitParser::parse_since_tag(
                temp.path(),
                TagSelection {
                    since_tag: Some(boundary),
                    ..TagSelection::default()
                },
            )
            .unwrap()
        };
        let expected = ["four", "three"];
        assert_eq!(descriptions(&since("1.0.0")), expected);
        assert_eq!(descriptions(&since(&ids[1].to_string())), expected);
        assert_eq!(descriptions(&since("HEAD~2")), expected);
        assert!(
            CommitParser::parse_since_tag(
                temp.path(),
                TagSelection {
                    since_tag: Some("no-such-revision"),
                    ..TagSelection::default()
                },
            )
            .is_err()
        );
    }

    #[test]
    fn tag_presence_tells_a_missing_tag_from_a_repository_without_tags() {
        let temp = tempfile::TempDir::new().unwrap();
        let (repo, ids) = repository_with(temp.path(), &["feat: one", "fix: two"]);
        let presence = |tag: &str| {
            CommitParser::tag_presence(temp.path(), tag, TagSelection::default()).unwrap()
        };

        assert_eq!(
            presence("0.2.0"),
            TagPresence {
                has_tag: false,
                has_any_version_tag: false
            }
        );

        repo.tag_reference("0.1.0", ids[0], gix::refs::transaction::PreviousValue::Any)
            .unwrap();
        assert_eq!(
            presence("0.2.0"),
            TagPresence {
                has_tag: false,
                has_any_version_tag: true
            }
        );
        assert!(presence("0.1.0").has_tag);
    }

    mod since_properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(24))]

            /// However a boundary is named, it selects the same commits: those
            /// after it, newest first.
            #[test]
            fn every_way_of_naming_a_boundary_selects_the_same_commits(
                total in 2_usize..9,
                back in 1_usize..8,
                abbreviated in 7_usize..40,
            ) {
                let back = back.min(total - 1);
                let messages: Vec<String> = (0..total).map(|n| format!("fix: change {n}")).collect();
                let refs: Vec<&str> = messages.iter().map(String::as_str).collect();
                let temp = tempfile::TempDir::new().unwrap();
                let (repo, ids) = repository_with(temp.path(), &refs);
                let boundary = ids[total - 1 - back];
                repo.tag_reference("9.9.9", boundary, gix::refs::transaction::PreviousValue::Any)
                    .unwrap();

                let since = |name: &str| {
                    let commits = CommitParser::parse_since_tag(
                        temp.path(),
                        TagSelection { since_tag: Some(name), ..TagSelection::default() },
                    )
                    .unwrap();
                    commits.iter().map(|c| c.description.clone()).collect::<Vec<_>>()
                };
                let expected: Vec<String> =
                    (total - back..total).rev().map(|n| format!("change {n}")).collect();
                let full = boundary.to_string();
                prop_assert_eq!(since("9.9.9"), expected.clone());
                prop_assert_eq!(since(&full), expected.clone());
                prop_assert_eq!(since(&full[..abbreviated.min(full.len())]), expected.clone());
                prop_assert_eq!(since(&format!("HEAD~{back}")), expected);
            }

            /// Text that names no revision is an error, never a silent "everything".
            #[test]
            fn a_name_that_is_no_revision_is_refused(name in "[a-z]{3,12}-[0-9]{3}") {
                let temp = tempfile::TempDir::new().unwrap();
                let (_repo, _ids) = repository_with(temp.path(), &["fix: one"]);
                let result = CommitParser::parse_since_tag(
                    temp.path(),
                    TagSelection { since_tag: Some(&name), ..TagSelection::default() },
                );
                prop_assert!(result.is_err());
            }
        }
    }
}
