//! What a CI provider reads from the git checkout it runs in.
//!
//! The repository is read in process with `gix`: cuenv does not run `git` to
//! learn about a checkout. Paths are relative to the root of the worktree.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use gix::bstr::BStr;
use gix::credentials::helper::Action;
use gix::remote::Direction;
use gix::remote::fetch::{Shallow, Tags};

/// Why a fetch did not happen.
type FetchError = Box<dyn std::error::Error + Send + Sync>;

/// What to fetch from `origin` into a shallow checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch<'a> {
    /// The tip of a branch, kept as `origin/<branch>`.
    Branch(&'a str),
    /// One commit, by its hash.
    Commit(&'a str),
    /// One more commit of history behind everything already fetched.
    OneMoreCommit,
}

/// Where a comparison with `HEAD` starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Since<'a> {
    /// The revision itself: `git diff <revision>..HEAD`.
    Revision(&'a str),
    /// The commit `HEAD` and the revision both descend from:
    /// `git diff <revision>...HEAD`.
    MergeBaseWith(&'a str),
}

/// Why `HEAD` could not be compared with a starting point.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompareError {
    /// The starting revision names nothing in this repository.
    #[error("revision '{revision}' was not found in this repository")]
    RevisionNotFound {
        /// The revision as it was given.
        revision: String,
    },
    /// The comparison needs history this shallow checkout does not have.
    #[error(
        "this checkout is shallow and the comparison with '{revision}' needs history past \
         its shallow boundary; fetch more history (for example `git fetch --unshallow`)"
    )]
    PastShallowBoundary {
        /// The revision as it was given.
        revision: String,
    },
    /// `HEAD` and the revision share no ancestor.
    #[error("HEAD and '{revision}' have no merge base")]
    NoMergeBase {
        /// The revision as it was given.
        revision: String,
    },
    /// The repository could not be read.
    #[error("the repository could not be read: {reason}")]
    Unreadable {
        /// What failed.
        reason: String,
    },
}

/// Why the uncommitted changes of a checkout could not be listed.
pub type StatusError = Box<dyn std::error::Error + Send + Sync>;

/// The git checkout a CI provider runs in. It is discovered once and shared:
/// every question is answered from the same repository.
#[derive(Debug)]
pub struct Checkout {
    repository: gix::ThreadSafeRepository,
    /// The token to offer `origin` when it asks who is fetching.
    token: Option<String>,
}

impl Checkout {
    /// The checkout around the working directory; `None` outside a
    /// repository.
    #[must_use]
    pub fn discover() -> Option<Self> {
        Self::around(Path::new("."))
    }

    /// The checkout around a directory; `None` outside a repository.
    #[must_use]
    pub fn around(directory: &Path) -> Option<Self> {
        let repository = gix::discover(directory).ok()?.into_sync();
        Some(Self {
            repository,
            token: None,
        })
    }

    /// Fetch with an access token. CI checkouts keep their token where only
    /// `git` looks for it, so the provider hands over the one it was given.
    #[must_use]
    pub fn with_token(mut self, token: &str) -> Self {
        self.token = (!token.is_empty()).then(|| token.to_string());
        self
    }

    /// Whether history was cut off when the repository was cloned.
    #[must_use]
    pub fn is_shallow(&self) -> bool {
        // A shallow file whose path cannot be represented is not a shallow
        // clone this checkout can read, so it counts as a full one.
        self.repository().is_shallow().is_ok_and(|shallow| shallow)
    }

    /// The root of the worktree, which changed files are relative to; `None`
    /// for a bare repository.
    #[must_use]
    pub fn root(&self) -> Option<PathBuf> {
        self.repository().workdir().map(Path::to_path_buf)
    }

    /// The repository, for the thread that asks.
    fn repository(&self) -> gix::Repository {
        self.repository.to_thread_local()
    }

    /// Whether a revision names a commit this checkout has.
    #[must_use]
    pub fn has_commit(&self, revision: &str) -> bool {
        commit(&self.repository(), revision).is_some()
    }

    /// Whether `HEAD` is a merge commit.
    #[must_use]
    pub fn head_is_merge(&self) -> bool {
        self.repository()
            .head_commit()
            .is_ok_and(|head| head.parent_ids().count() > 1)
    }

    /// Whether `HEAD` is the commit with this hash.
    #[must_use]
    pub fn head_is(&self, sha: &str) -> bool {
        self.repository()
            .head_id()
            .is_ok_and(|head| head.to_string().eq_ignore_ascii_case(sha))
    }

    /// The commit hash `HEAD` points to; `None` for an unborn branch or
    /// unreadable `HEAD`.
    #[must_use]
    pub fn head_sha(&self) -> Option<String> {
        self.repository()
            .head_id()
            .ok()
            .map(|head| head.to_string())
    }

    /// The files that differ between a starting point and `HEAD`; `None` when
    /// either side is missing, as it is past the edge of a shallow clone.
    ///
    /// A renamed file is reported under both names, because both the project
    /// it left and the one it joined have changed.
    #[must_use]
    pub fn changed(&self, since: Since<'_>) -> Option<Vec<PathBuf>> {
        self.compare(since).ok()
    }

    /// The files that differ between a starting point and `HEAD`, or why the
    /// two cannot be compared.
    ///
    /// # Errors
    ///
    /// Fails when the revision is not in the repository, when it shares no
    /// history with `HEAD`, when the history needed lies past the boundary of
    /// a shallow checkout, or when the repository cannot be read.
    pub fn compare(&self, since: Since<'_>) -> Result<Vec<PathBuf>, CompareError> {
        let repository = self.repository();
        let unreadable = |reason: String| CompareError::Unreadable { reason };
        let shallow = repository
            .is_shallow()
            .map_err(|error| unreadable(format!("the shallow boundary: {error}")))?;
        let missing = |revision: &str| {
            if shallow {
                CompareError::PastShallowBoundary {
                    revision: revision.to_string(),
                }
            } else {
                CompareError::RevisionNotFound {
                    revision: revision.to_string(),
                }
            }
        };

        let head = repository
            .head_commit()
            .map_err(|error| unreadable(format!("HEAD: {error}")))?;
        let from = match since {
            Since::Revision(revision) => {
                commit(&repository, revision).ok_or_else(|| missing(revision))?
            }
            Since::MergeBaseWith(revision) => {
                let other = commit(&repository, revision).ok_or_else(|| missing(revision))?;
                let base = repository
                    .merge_base(other.id, head.id)
                    .ok()
                    .flatten()
                    .ok_or_else(|| {
                        if shallow {
                            missing(revision)
                        } else {
                            CompareError::NoMergeBase {
                                revision: revision.to_string(),
                            }
                        }
                    })?;
                base.object()
                    .ok()
                    .and_then(|object| object.try_into_commit().ok())
                    .ok_or_else(|| missing(revision))?
            }
        };
        let from_tree = from
            .tree()
            .map_err(|error| unreadable(format!("the tree of the starting commit: {error}")))?;
        let head_tree = head
            .tree()
            .map_err(|error| unreadable(format!("the tree of HEAD: {error}")))?;
        changed_between(&repository, &from_tree, &head_tree)
            .ok_or_else(|| unreadable("the two trees could not be compared".to_string()))
    }

    /// Fetch from `origin` over the remote's own transport. cuenv runs no
    /// `git`; an SSH remote is reached through the `ssh` program, as git
    /// reaches it.
    ///
    /// # Errors
    ///
    /// Fails when there is no `origin`, it cannot be reached, or it does not
    /// have what was asked for.
    pub fn fetch(&self, fetch: Fetch<'_>) -> Result<(), FetchError> {
        let repository = self.repository();
        let mut origin = repository.find_remote("origin")?;
        let depth = match fetch {
            Fetch::Branch(branch) => {
                let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
                origin.replace_refspecs(Some(refspec.as_str()), Direction::Fetch)?;
                Shallow::DepthAtRemote(NonZeroU32::MIN)
            }
            Fetch::Commit(sha) => {
                origin.replace_refspecs(Some(sha), Direction::Fetch)?;
                Shallow::DepthAtRemote(NonZeroU32::MIN)
            }
            Fetch::OneMoreCommit => Shallow::Deepen(1),
        };
        let origin = origin.with_fetch_tags(Tags::None);
        let connection = origin.connect(Direction::Fetch)?;
        let connection = match self.token.as_deref() {
            Some(token) => connection.with_credentials(answering_with(token)),
            None => connection,
        };
        connection
            .prepare_fetch(
                gix::progress::Discard,
                gix::remote::ref_map::Options::default(),
            )?
            .with_shallow(depth)
            .receive(gix::progress::Discard, &AtomicBool::new(false))?;
        Ok(())
    }

    /// The tracked files that differ from `HEAD` in the index or the
    /// worktree: `git diff HEAD`.
    ///
    /// A renamed file is reported under both names, as [`Self::changed`]
    /// reports it.
    ///
    /// # Errors
    ///
    /// Fails when the index or a tracked file cannot be read: a change that
    /// cannot be seen is not the absence of one.
    pub fn uncommitted(&self) -> Result<Vec<PathBuf>, StatusError> {
        let changes = self
            .repository()
            .status(gix::progress::Discard)?
            .untracked_files(gix::status::UntrackedFiles::None)
            .index_worktree_rewrites(None)
            .tree_index_track_renames(gix::status::tree_index::TrackRenames::Disabled)
            .into_iter(None)?;
        let paths = changes
            .map(|change| Ok(path(change?.location())))
            .collect::<Result<BTreeSet<PathBuf>, StatusError>>()?;
        Ok(paths.into_iter().collect())
    }

    /// Every symbolic link the index tracks, from the root.
    #[must_use]
    pub fn tracked_links(&self) -> Vec<PathBuf> {
        self.repository().index_or_empty().map_or_default(|index| {
            index
                .entries()
                .iter()
                .filter(|entry| entry.mode == gix::index::entry::Mode::SYMLINK)
                .map(|entry| path(entry.path(&index)))
                .collect()
        })
    }

    /// Every file the index tracks: `git ls-files` from the root.
    #[must_use]
    pub fn tracked_files(&self) -> Vec<PathBuf> {
        self.repository().index_or_empty().map_or_default(|index| {
            let paths: BTreeSet<PathBuf> = index
                .entries()
                .iter()
                .map(|entry| path(entry.path(&index)))
                .collect();
            paths.into_iter().collect()
        })
    }
}

/// The commit a revision names.
fn commit<'repository>(
    repository: &'repository gix::Repository,
    revision: &str,
) -> Option<gix::Commit<'repository>> {
    let id = repository.rev_parse_single(revision).ok()?;
    id.object().ok()?.peel_to_commit().ok()
}

/// The files that differ between two trees.
fn changed_between(
    repository: &gix::Repository,
    from: &gix::Tree<'_>,
    to: &gix::Tree<'_>,
) -> Option<Vec<PathBuf>> {
    let options = gix::diff::Options::default().with_rewrites(None);
    let changes = repository.diff_tree_to_tree(from, to, options).ok()?;
    Some(
        changes
            .iter()
            .filter(|change| !change.entry_mode().is_tree())
            .map(|change| path(change.location()))
            .collect(),
    )
}

/// A credentials callback that answers with an access token. It cannot
/// fail, so it does not choose the error a caller expects of it.
fn answering_with<Failure>(
    token: &str,
) -> impl FnMut(Action) -> Result<Option<gix::credentials::protocol::Outcome>, Failure> + '_ {
    move |action| Ok(token_identity(action, token))
}

/// The checkout a CI run is in, as a provider asks about it.
///
/// It is looked for the first time it is needed and kept, so every question
/// is answered from the same repository. Outside a repository nothing is
/// known: no commit exists, nothing changed and nothing is tracked.
#[derive(Debug, Default)]
pub struct RunCheckout {
    /// The token to offer `origin` when it asks who is fetching.
    token: Option<String>,
    checkout: OnceLock<Option<Checkout>>,
}

impl RunCheckout {
    /// The checkout of a run that fetches with an access token.
    #[must_use]
    pub fn with_token(token: &str) -> Self {
        Self {
            token: Some(token.to_string()),
            checkout: OnceLock::new(),
        }
    }

    fn checkout(&self) -> Option<&Checkout> {
        self.checkout
            .get_or_init(|| {
                let checkout = Checkout::discover()?;
                Some(match self.token.as_deref() {
                    Some(token) => checkout.with_token(token),
                    None => checkout,
                })
            })
            .as_ref()
    }

    /// Whether history was cut off when the repository was cloned.
    #[must_use]
    pub fn is_shallow(&self) -> bool {
        self.checkout().is_some_and(Checkout::is_shallow)
    }

    /// Fetch from `origin`, and say whether that worked.
    pub fn fetch(&self, fetch: Fetch<'_>) -> bool {
        tracing::debug!("Fetching {fetch:?}");
        self.checkout().is_some_and(|checkout| {
            checkout
                .fetch(fetch)
                .inspect_err(|error| tracing::debug!("Could not fetch {fetch:?}: {error}"))
                .is_ok()
        })
    }

    /// Whether a revision names a commit the checkout has.
    #[must_use]
    pub fn has_commit(&self, revision: &str) -> bool {
        self.checkout()
            .is_some_and(|checkout| checkout.has_commit(revision))
    }

    /// Whether `HEAD` is a merge commit.
    #[must_use]
    pub fn head_is_merge(&self) -> bool {
        self.checkout().is_some_and(Checkout::head_is_merge)
    }

    /// Whether `HEAD` is the commit with this hash.
    #[must_use]
    pub fn head_is(&self, sha: &str) -> bool {
        self.checkout()
            .is_some_and(|checkout| checkout.head_is(sha))
    }

    /// The files that differ between a starting point and `HEAD` (see
    /// [`Checkout::changed`]).
    #[must_use]
    pub fn changed(&self, since: Since<'_>) -> Option<Vec<PathBuf>> {
        tracing::debug!("Comparing HEAD with {since:?}");
        self.checkout()?.changed(since)
    }

    /// Every file the index tracks.
    #[must_use]
    pub fn tracked_files(&self) -> Vec<PathBuf> {
        self.checkout().map_or_default(Checkout::tracked_files)
    }
}

/// Answer a remote that asks for credentials with an access token.
fn token_identity(action: Action, token: &str) -> Option<gix::credentials::protocol::Outcome> {
    match action {
        Action::Get(context) => Some(gix::credentials::protocol::Outcome {
            credentials: gix::sec::identity::Credentials::UsernamePassword {
                username: "x-access-token".to_string(),
                password: token.to_string(),
                oauth_refresh_token: None,
            },
            next: context.into(),
        }),
        Action::Store(_) | Action::Erase(_) => None,
    }
}

/// A path of the repository as a path of the filesystem.
fn path(location: &BStr) -> PathBuf {
    gix::path::from_bstr(location).map_or_else(
        |_| PathBuf::from(String::from_utf8_lossy(location.as_ref()).into_owned()),
        std::borrow::Cow::into_owned,
    )
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
