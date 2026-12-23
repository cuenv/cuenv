//! Symbolic links that stay links in an execution root.
//!
//! A task is staged from its declared inputs. Following a link and copying
//! what it points at (see [`Links::Follow`](crate::walker::Links)) is right
//! for a link to a source file, and wrong for a link whose meaning is where
//! it points: an isolated Bun or pnpm install links `node_modules/<pkg>` to a
//! store entry whose sibling links name the package's own dependencies, and
//! `node_modules/.bin/<tool>` to a script that finds its files relative to
//! its real location. A copy of either loses the layout.
//!
//! A link is kept when what it points at is itself an input of the action.
//! A link that something was selected through, and whose destination is not
//! an input, is an error for a task that runs in an execution root: the task
//! would see a copy of what the link points at, which is the layout-losing
//! copy above, or fail on it later, and a key that does not say which
//! is not a key. The error names the link; what it points at has to be
//! declared.

use crate::hasher::HashedInput;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

/// The text of a link at `link` that points at `target`, both relative to
/// the workspace root: relative to the directory that holds the link, with
/// forward slashes.
///
/// `None` when either path is not made of plain UTF-8 names.
pub fn link_text(link: &Path, target: &Path) -> Option<String> {
    let holder: Vec<&str> = names(link.parent()?)?;
    let target: Vec<&str> = names(target)?;
    let shared = holder
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts: Vec<&str> = vec![".."; holder.len() - shared];
    parts.extend(&target[shared..]);
    if parts.is_empty() {
        return Some(".".to_string());
    }
    Some(parts.join("/"))
}

fn names(path: &Path) -> Option<Vec<&str>> {
    path.components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect()
}

/// Where the link `link` with the text `text` points, as a path relative to
/// the workspace root, or `None` when it points out of it.
#[must_use]
pub fn link_destination(link: &Path, text: &str) -> Option<PathBuf> {
    let mut resolved: Vec<&std::ffi::OsStr> = link
        .parent()?
        .components()
        .map(|component| match component {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect::<Option<_>>()?;
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                resolved.pop()?;
            }
            name => resolved.push(std::ffi::OsStr::new(name)),
        }
    }
    Some(resolved.into_iter().collect())
}

/// Keep the links of `inputs` whose destination is itself an input, and
/// drop the files that were reached through them.
///
/// `inputs` is every input of one action, as walks that preserve links
/// returned them: a link is listed next to the files it was followed to.
/// A link that is kept replaces what its walk copied under its name.
///
/// # Errors
///
/// Returns the first link that files were selected through, in path order,
/// whose destination is not an input, when `uncovered` is
/// [`Uncovered::Refuse`]. With [`Uncovered::Follow`] such a link is left out
/// and what was copied stays, so an action that is not staged into an
/// execution root behaves as it always did.
pub fn preserve_covered_links(
    inputs: Vec<HashedInput>,
    uncovered: Uncovered,
) -> Result<Vec<HashedInput>, UncoveredLink> {
    if !inputs.iter().any(HashedInput::is_link) {
        return Ok(inputs);
    }
    let (candidates, files): (Vec<_>, Vec<_>) = inputs.into_iter().partition(HashedInput::is_link);
    let candidate_paths: BTreeSet<&Path> = candidates
        .iter()
        .map(|candidate| candidate.relative_path.as_path())
        .collect();

    // What can be linked to: files that were selected in their own right,
    // not through a link, and the links themselves, which may chain.
    let mut present: BTreeSet<PathBuf> = files
        .iter()
        .filter(|file| {
            !file
                .relative_path
                .ancestors()
                .skip(1)
                .any(|ancestor| candidate_paths.contains(ancestor))
        })
        .map(|file| file.relative_path.clone())
        .collect();
    present.extend(candidates.iter().map(|link| link.relative_path.clone()));
    let everything: BTreeSet<&Path> = files
        .iter()
        .map(|file| file.relative_path.as_path())
        .collect();

    let mut kept: Vec<HashedInput> = Vec::new();
    for candidate in candidates {
        let Some(text) = candidate.link_target.as_deref() else {
            continue;
        };
        if kept
            .iter()
            .any(|link| link.relative_path == candidate.relative_path)
        {
            continue;
        }
        let selected = everything
            .range::<&Path, _>(candidate.relative_path.as_path()..)
            .next()
            .is_some_and(|path| path.starts_with(&candidate.relative_path));
        let covered = link_destination(&candidate.relative_path, text)
            .is_some_and(|destination| holds(&present, &destination, &candidate.relative_path));
        if selected && covered {
            kept.push(candidate);
        } else if selected && uncovered == Uncovered::Refuse {
            return Err(UncoveredLink {
                link: candidate.relative_path,
                target: text.to_string(),
            });
        }
    }

    let kept_paths: Vec<&Path> = kept
        .iter()
        .map(|link| link.relative_path.as_path())
        .collect();
    let mut result: Vec<HashedInput> = files
        .into_iter()
        .filter(|file| {
            !kept_paths
                .iter()
                .any(|link| file.relative_path.starts_with(link))
        })
        .collect();
    result.extend(kept);
    Ok(result)
}

/// What to do with a link whose destination is not an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uncovered {
    /// Follow it: the files it led to are inputs in its place.
    Follow,
    /// Refuse it.
    Refuse,
}

/// A link that files were selected through, and whose destination is not an
/// input of the action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncoveredLink {
    /// The link, relative to the workspace root.
    pub link: PathBuf,
    /// Its text.
    pub target: String,
}

impl std::fmt::Display for UncoveredLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "link '{}' points at '{}', which is not one of the task's inputs",
            self.link.display(),
            self.target
        )
    }
}

impl std::error::Error for UncoveredLink {}

/// Whether anything at or beneath `destination` is present, other than at
/// the link's own path.
fn holds(present: &BTreeSet<PathBuf>, destination: &Path, link: &Path) -> bool {
    present
        .range(destination.to_path_buf()..)
        .take_while(|path| path.starts_with(destination))
        .any(|path| path != link)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> HashedInput {
        HashedInput {
            relative_path: PathBuf::from(path),
            absolute_path: PathBuf::from("/real").join(path),
            sha256: "00".repeat(32),
            size: 1,
            is_executable: false,
            link_target: None,
            tree: None,
        }
    }

    fn link(path: &str, text: &str) -> HashedInput {
        HashedInput {
            relative_path: PathBuf::from(path),
            absolute_path: PathBuf::from("/real").join(path),
            sha256: String::new(),
            size: 0,
            is_executable: false,
            link_target: Some(text.to_string()),
            tree: None,
        }
    }

    fn paths(inputs: &[HashedInput]) -> Vec<String> {
        let mut paths: Vec<String> = inputs
            .iter()
            .map(|input| {
                let path = input.relative_path.display().to_string();
                input
                    .link_target
                    .as_ref()
                    .map_or(path.clone(), |text| format!("{path} -> {text}"))
            })
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn link_text_is_relative_to_the_directory_holding_the_link() {
        let text = |link: &str, target: &str| link_text(Path::new(link), Path::new(target));
        assert_eq!(
            text(
                "packages/p/node_modules/semver",
                "node_modules/.bun/semver@7/node_modules/semver"
            )
            .as_deref(),
            Some("../../../node_modules/.bun/semver@7/node_modules/semver")
        );
        assert_eq!(text("a/link", "a/target").as_deref(), Some("target"));
        assert_eq!(text("link", "dir/file").as_deref(), Some("dir/file"));
        assert_eq!(text("a/b/link", "c").as_deref(), Some("../../c"));
    }

    #[test]
    fn link_destination_undoes_link_text() {
        let destination = |link: &str, text: &str| link_destination(Path::new(link), text);
        assert_eq!(
            destination("a/b/link", "../../c/d"),
            Some(PathBuf::from("c/d"))
        );
        assert_eq!(destination("a/link", "../../x"), None);
        assert_eq!(destination("a/link", "./t"), Some(PathBuf::from("a/t")));
    }

    #[test]
    fn a_link_whose_destination_is_an_input_stays_a_link() {
        let inputs = vec![
            // Followed through the directory link `app/lib`.
            file("app/lib/index.js"),
            link("app/lib", "../shared/lib"),
            file("shared/lib/index.js"),
        ];
        let result = preserve_covered_links(inputs, Uncovered::Follow).unwrap();
        assert_eq!(
            paths(&result),
            vec!["app/lib -> ../shared/lib", "shared/lib/index.js"]
        );
    }

    #[test]
    fn a_link_to_something_that_is_not_an_input_is_followed_as_before() {
        let inputs = vec![file("app/lib/index.js"), link("app/lib", "../shared/lib")];
        let result = preserve_covered_links(inputs, Uncovered::Follow).unwrap();
        assert_eq!(paths(&result), vec!["app/lib/index.js"]);
    }

    #[test]
    fn a_file_link_replaces_the_copy_at_its_path() {
        let inputs = vec![
            file("bin/tool"),
            link("bin/tool", "../lib/tool.js"),
            file("lib/tool.js"),
        ];
        let result = preserve_covered_links(inputs, Uncovered::Follow).unwrap();
        assert_eq!(
            paths(&result),
            vec!["bin/tool -> ../lib/tool.js", "lib/tool.js"]
        );
    }

    #[test]
    fn a_link_nothing_selected_through_is_not_an_input() {
        let inputs = vec![link("app/lib", "../shared/lib"), file("shared/lib/a.js")];
        let result = preserve_covered_links(inputs, Uncovered::Follow).unwrap();
        assert_eq!(paths(&result), vec!["shared/lib/a.js"]);
    }

    #[test]
    fn what_is_only_reachable_through_a_link_does_not_cover_another_link() {
        // `b` points into `a`'s followed copy, which is dropped if `a` stays
        // a link: only `real/x` itself can be linked to.
        let inputs = vec![
            file("a/x"),
            link("a", "real"),
            file("real/x"),
            file("b/y"),
            link("b", "a"),
        ];
        let result = preserve_covered_links(inputs, Uncovered::Follow).unwrap();
        assert_eq!(paths(&result), vec!["a -> real", "b -> a", "real/x"]);
    }

    #[test]
    fn inputs_without_links_pass_through_untouched() {
        let inputs = vec![file("a"), file("b/c")];
        assert_eq!(
            preserve_covered_links(inputs.clone(), Uncovered::Refuse).unwrap(),
            inputs
        );
    }

    #[test]
    fn a_link_to_something_that_is_not_an_input_is_refused_when_asked() {
        let inputs = vec![file("app/lib/index.js"), link("app/lib", "../shared/lib")];
        let refused = preserve_covered_links(inputs, Uncovered::Refuse).unwrap_err();
        assert_eq!(refused.link, PathBuf::from("app/lib"));
        assert_eq!(refused.target, "../shared/lib");
        assert_eq!(
            refused.to_string(),
            "link 'app/lib' points at '../shared/lib', which is not one of the task's inputs"
        );
    }

    #[test]
    fn a_link_nothing_selected_through_is_never_refused() {
        let inputs = vec![link("app/lib", "../shared/lib"), file("shared/lib/a.js")];
        assert!(preserve_covered_links(inputs, Uncovered::Refuse).is_ok());
    }
}
