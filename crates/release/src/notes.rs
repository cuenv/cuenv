//! Release notes drafted from conventional commits.
//!
//! The draft is a starting point for a person to edit: it groups commit
//! subjects the way hand-written notes do and links the pull request a squash
//! merge names at the end of its subject, such as `fix(homebrew): ... (#755)`.

use crate::conventional::ConventionalCommit;
use std::fmt::Write;

/// What a release's notes are drafted from.
#[derive(Debug, Clone, Copy)]
pub struct ReleaseNotes<'a> {
    /// Project name, for the heading.
    pub title: &'a str,
    /// Version being released.
    pub version: &'a str,
    /// The commits that went into the release.
    pub commits: &'a [ConventionalCommit],
    /// Repository URL (for example `https://github.com/cuenv/cuenv`); it turns
    /// a trailing `(#123)` of a subject into a link. Without it the number
    /// stays as text.
    pub repository_url: Option<&'a str>,
}

/// Renders release notes for a version from the commits that went into it.
///
/// Commits of type `release` are left out: they are the release itself.
#[must_use]
pub fn render_release_notes(notes: &ReleaseNotes<'_>) -> String {
    let sections = [
        ("Breaking changes", Section::Breaking),
        ("Features", Section::Features),
        ("Fixes", Section::Fixes),
        ("Internal", Section::Internal),
    ];

    let mut text = format!("# {} {}\n", notes.title, notes.version);
    for (heading, section) in sections {
        let items: Vec<String> = notes
            .commits
            .iter()
            .filter(|commit| commit.commit_type != "release")
            .filter(|commit| Section::of(commit) == section)
            .map(|commit| describe(&commit.description, notes.repository_url))
            .collect();
        if items.is_empty() {
            continue;
        }
        let _ = write!(text, "\n## {heading}\n\n");
        for item in items {
            let _ = writeln!(text, "- {item}");
        }
    }
    text
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Breaking,
    Features,
    Fixes,
    Internal,
}

impl Section {
    fn of(commit: &ConventionalCommit) -> Self {
        if commit.breaking {
            return Self::Breaking;
        }
        match commit.commit_type.as_str() {
            "feat" => Self::Features,
            "fix" | "perf" => Self::Fixes,
            _ => Self::Internal,
        }
    }
}

/// Turns a trailing ` (#123)` into a pull request link.
fn describe(description: &str, repository_url: Option<&str>) -> String {
    let Some((text, number)) = description
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" (#"))
        .filter(|(_, number)| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
    else {
        return description.to_string();
    };
    match repository_url {
        Some(url) => format!("{text} ([#{number}]({url}/pull/{number}))"),
        None => format!("{text} (#{number})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(commit_type: &str, description: &str) -> ConventionalCommit {
        ConventionalCommit {
            commit_type: commit_type.to_string(),
            scope: Some("scope".to_string()),
            breaking: false,
            description: description.to_string(),
            body: None,
            hash: "0".repeat(40),
        }
    }

    fn breaking(mut commit: ConventionalCommit) -> ConventionalCommit {
        commit.breaking = true;
        commit
    }

    #[test]
    fn groups_commits_and_links_pull_requests() {
        let commits = vec![
            commit("feat", "add release check (#757)"),
            commit("fix", "push the formula as text (#755)"),
            commit("refactor", "split the module (#751)"),
            breaking(commit("feat", "drop the old flag (#700)")),
            commit("release", "0.82.0 (#754)"),
        ];
        let notes = render_release_notes(&ReleaseNotes {
            title: "cuenv",
            version: "0.83.0",
            commits: &commits,
            repository_url: Some("https://github.com/cuenv/cuenv"),
        });
        assert_eq!(
            notes,
            "# cuenv 0.83.0\n\n\
             ## Breaking changes\n\n\
             - drop the old flag ([#700](https://code.rawkode.dev/cuenv/monorepo/-/issues/700))\n\n\
             ## Features\n\n\
             - add release check ([#757](https://github.com/cuenv/cuenv/pull/757))\n\n\
             ## Fixes\n\n\
             - push the formula as text ([#755](https://github.com/cuenv/cuenv/pull/755))\n\n\
             ## Internal\n\n\
             - split the module ([#751](https://github.com/cuenv/cuenv/pull/751))\n"
        );
    }

    #[test]
    fn keeps_the_number_as_text_without_a_repository() {
        let commits = [commit("fix", "x (#9)")];
        let notes = render_release_notes(&ReleaseNotes {
            title: "tool",
            version: "1.0.0",
            commits: &commits,
            repository_url: None,
        });
        assert!(notes.contains("- x (#9)\n"));
    }

    #[test]
    fn leaves_other_parentheses_alone() {
        assert_eq!(describe("handle (edge) case", None), "handle (edge) case");
        assert_eq!(describe("see (#abc)", None), "see (#abc)");
    }
}
