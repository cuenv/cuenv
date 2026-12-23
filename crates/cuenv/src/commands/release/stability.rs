//! The stability baseline of a release (`docs/src/content/docs/reference/stability.md`).
//!
//! A project that keeps `tests/schema-compat/testdata/stable/` promises that
//! what those fixtures declare keeps evaluating. CI evaluates the copy taken
//! at the last release (`tests/schema-compat/testdata/released/<version>/`)
//! against the current schema, so the copy must be refreshed when a release is
//! prepared. A release also announces what it deprecates, written down while
//! the work happens in `docs/releases/unreleased.md` and moved into the notes
//! of the release that ships it.

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

/// The fixtures a project promises to keep evaluating.
const STABLE: &str = "tests/schema-compat/testdata/stable";
/// The copies of those fixtures taken at releases, one directory per version.
const RELEASED: &str = "tests/schema-compat/testdata/released";
/// Deprecations written down since the last release.
const UNRELEASED: &str = "docs/releases/unreleased.md";
/// The heading of the section that lists deprecations, in notes and in
/// `unreleased.md`.
const HEADING: &str = "## Deprecations";

fn configuration(what: &str, path: &Path, error: &std::io::Error) -> cuenv_core::Error {
    cuenv_core::Error::configuration(format!("Failed to {what} {}: {error}", path.display()))
}

/// Whether the project keeps stable fixtures.
pub(super) fn tracks_stability(root: &Path) -> bool {
    root.join(STABLE).is_dir()
}

/// The path of the draft deprecations file, which exists only between
/// releases.
pub(super) fn unreleased_notes(root: &Path) -> PathBuf {
    root.join(UNRELEASED)
}

/// The version the committed baseline was taken at, when there is exactly one.
pub(super) fn baseline_version(root: &Path) -> Option<String> {
    let mut versions = fs::read_dir(root.join(RELEASED))
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned());
    let only = versions.next()?;
    versions.next().is_none().then_some(only)
}

/// Replaces the baseline with a copy of the stable fixtures, named `version`.
///
/// # Errors
///
/// Returns an error when a fixture cannot be read or the baseline cannot be
/// written.
pub(super) fn refresh_baseline(root: &Path, version: &str) -> cuenv_core::Result<()> {
    let released = root.join(RELEASED);
    if let Ok(entries) = fs::read_dir(&released) {
        let previous: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        for path in previous {
            fs::remove_dir_all(&path).map_err(|e| configuration("remove", &path, &e))?;
        }
    }
    copy_tree(&root.join(STABLE), &released.join(version))
}

fn copy_tree(from: &Path, to: &Path) -> cuenv_core::Result<()> {
    fs::create_dir_all(to).map_err(|e| configuration("create", to, &e))?;
    let entries = fs::read_dir(from).map_err(|e| configuration("read", from, &e))?;
    for entry in entries.flatten() {
        let source = entry.path();
        let target = to.join(entry.file_name());
        if source.is_dir() {
            copy_tree(&source, &target)?;
        } else {
            fs::copy(&source, &target).map_err(|e| configuration("copy", &source, &e))?;
        }
    }
    Ok(())
}

/// The sections `unreleased.md` collected, for the notes of the release being
/// prepared: every section it holds, then "Deprecations" (the collected entries
/// or "None."). The draft file is removed, so that the next release starts from
/// nothing.
///
/// # Errors
///
/// Returns an error when the draft cannot be read or removed.
pub(super) fn take_unreleased(root: &Path) -> cuenv_core::Result<String> {
    let path = unreleased_notes(root);
    let sections = match fs::read_to_string(&path) {
        Ok(text) => sections(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(configuration("read", &path, &e)),
    };
    if path.exists() {
        fs::remove_file(&path).map_err(|e| configuration("remove", &path, &e))?;
    }
    let mut text = String::new();
    let mut deprecations = String::new();
    for (heading, body) in sections {
        if heading == HEADING {
            deprecations = body;
        } else if !body.is_empty() {
            let _ = write!(text, "\n{heading}\n\n{body}\n");
        }
    }
    let deprecations = if deprecations.is_empty() {
        "None."
    } else {
        &deprecations
    };
    let _ = write!(text, "\n{HEADING}\n\n{deprecations}\n");
    Ok(text)
}

/// Adds what `unreleased.md` collected to release notes that already exist,
/// and removes the draft.
///
/// Hand-written text is never changed. A section the notes already have gets
/// the blocks (paragraphs and lists, separated by blank lines) it lacks at its
/// end; a section it lacks is added before "Deprecations", or at the end. A
/// block that is already there is not added again, so running this twice, or
/// writing the same entry in both files, repeats nothing. "Deprecations" is
/// added only when the draft has an entry for it.
///
/// # Errors
///
/// Returns an error when the notes or the draft cannot be read or written.
pub(super) fn merge_unreleased(root: &Path, notes: &Path) -> cuenv_core::Result<()> {
    let path = unreleased_notes(root);
    let draft = match fs::read_to_string(&path) {
        Ok(text) => sections(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(configuration("read", &path, &e)),
    };
    let existing = fs::read_to_string(notes).map_err(|e| configuration("read", notes, &e))?;
    let (head, mut merged) = split_sections(&existing);
    for (heading, body) in draft {
        if body.is_empty() {
            continue;
        }
        if let Some((_, text)) = merged.iter_mut().find(|(found, _)| *found == heading) {
            append_blocks(text, &body);
        } else {
            let at = merged
                .iter()
                .position(|(found, _)| found == HEADING)
                .filter(|_| heading != HEADING)
                .unwrap_or(merged.len());
            merged.insert(at, (heading, body));
        }
    }
    let mut text = head.trim_end().to_string();
    text.push('\n');
    for (heading, body) in merged {
        let _ = write!(text, "\n{heading}\n\n{}\n", body.trim());
    }
    fs::write(notes, text).map_err(|e| configuration("write", notes, &e))?;
    fs::remove_file(&path).map_err(|e| configuration("remove", &path, &e))
}

/// Notes split into what precedes the first `## ` heading and the sections.
fn split_sections(text: &str) -> (String, Vec<(String, String)>) {
    let at = text
        .lines()
        .position(|line| line.starts_with("## "))
        .unwrap_or_else(|| text.lines().count());
    let head: Vec<&str> = text.lines().take(at).collect();
    let rest: Vec<&str> = text.lines().skip(at).collect();
    (head.join("\n"), sections(&rest.join("\n")))
}

fn blocks(text: &str) -> Vec<String> {
    text.split("\n\n")
        .map(|block| block.trim().to_string())
        .filter(|block| !block.is_empty())
        .collect()
}

/// Adds the blocks of `addition` that `text` does not hold yet.
fn append_blocks(text: &mut String, addition: &str) {
    let present = blocks(text);
    for block in blocks(addition) {
        if !present.contains(&block) {
            let _ = write!(text, "\n\n{block}");
        }
    }
}

/// The `## ` sections of a draft, each with its heading line and trimmed body.
fn sections(text: &str) -> Vec<(String, String)> {
    let mut found: Vec<(String, Vec<&str>)> = Vec::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            found.push((line.trim_end().to_string(), Vec::new()));
        } else if let Some((_, body)) = found.last_mut() {
            body.push(line);
        }
    }
    found
        .into_iter()
        .map(|(heading, body)| (heading, body.join("\n").trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn project() -> TempDir {
        let temp = TempDir::new().unwrap();
        let fixture = temp.path().join(STABLE).join("tasks");
        fs::create_dir_all(&fixture).unwrap();
        fs::write(fixture.join("env.cue"), "package compat\n").unwrap();
        temp
    }

    #[test]
    fn a_project_without_stable_fixtures_is_not_tracked() {
        assert!(!tracks_stability(TempDir::new().unwrap().path()));
        assert!(tracks_stability(project().path()));
    }

    #[test]
    fn refreshing_replaces_the_previous_baseline() {
        let temp = project();
        let root = temp.path();
        refresh_baseline(root, "1.0.0").unwrap();
        assert_eq!(baseline_version(root).as_deref(), Some("1.0.0"));

        fs::write(
            root.join(STABLE).join("tasks/extra.cue"),
            "package compat\n",
        )
        .unwrap();
        refresh_baseline(root, "1.1.0").unwrap();
        assert_eq!(baseline_version(root).as_deref(), Some("1.1.0"));
        assert!(!root.join(RELEASED).join("1.0.0").exists());
        assert!(root.join(RELEASED).join("1.1.0/tasks/extra.cue").is_file());
    }

    #[test]
    fn two_baselines_are_no_baseline() {
        let temp = project();
        fs::create_dir_all(temp.path().join(RELEASED).join("1.0.0")).unwrap();
        fs::create_dir_all(temp.path().join(RELEASED).join("1.1.0")).unwrap();
        assert_eq!(baseline_version(temp.path()), None);
    }

    #[test]
    fn the_draft_moves_into_the_notes() {
        let temp = project();
        let root = temp.path();
        fs::create_dir_all(root.join("docs/releases")).unwrap();
        fs::write(
            unreleased_notes(root),
            "# Unreleased\n\n## Adopters\n\n- Expect a new job.\n\n## Deprecations\n\n- `tasks` (deprecated in 1.0.0): `timeout` is replaced.\n",
        )
        .unwrap();

        let text = take_unreleased(root).unwrap();
        assert_eq!(
            text,
            "\n## Adopters\n\n- Expect a new job.\n\n## Deprecations\n\n- `tasks` (deprecated in 1.0.0): `timeout` is replaced.\n"
        );
        assert!(!unreleased_notes(root).exists());
        assert_eq!(
            take_unreleased(root).unwrap(),
            "\n## Deprecations\n\nNone.\n"
        );
    }

    #[test]
    fn merging_keeps_hand_written_notes_and_repeats_nothing() {
        let temp = project();
        let root = temp.path();
        fs::create_dir_all(root.join("docs/releases")).unwrap();
        let notes = root.join("docs/releases/1.0.0.md");
        fs::write(
            &notes,
            "# cuenv 1.0.0\n\nIntro by hand.\n\n## Adopters\n\n- Expect a new job.\n\n## Fixes\n\n- Something.\n",
        )
        .unwrap();
        let draft = "# Unreleased\n\n## Adopters\n\n- Expect a new job.\n\n- A second thing.\n\n## Deprecations\n\n- `tasks` (deprecated in 1.0.0): x.\n\n## Empty\n";
        fs::write(unreleased_notes(root), draft).unwrap();

        merge_unreleased(root, &notes).unwrap();
        let merged = fs::read_to_string(&notes).unwrap();
        assert_eq!(
            merged,
            "# cuenv 1.0.0\n\nIntro by hand.\n\n## Adopters\n\n- Expect a new job.\n\n- A second thing.\n\n## Fixes\n\n- Something.\n\n## Deprecations\n\n- `tasks` (deprecated in 1.0.0): x.\n"
        );
        assert!(!unreleased_notes(root).exists());

        // The same entries written again, and merged again, change nothing.
        fs::write(unreleased_notes(root), draft).unwrap();
        merge_unreleased(root, &notes).unwrap();
        assert_eq!(fs::read_to_string(&notes).unwrap(), merged);

        // Without a draft there is nothing to do.
        merge_unreleased(root, &notes).unwrap();
        assert_eq!(fs::read_to_string(&notes).unwrap(), merged);
    }

    #[test]
    fn a_new_section_goes_before_deprecations() {
        let temp = project();
        let root = temp.path();
        fs::create_dir_all(root.join("docs/releases")).unwrap();
        let notes = root.join("docs/releases/1.0.0.md");
        fs::write(&notes, "# cuenv 1.0.0\n\n## Deprecations\n\nNone.\n").unwrap();
        fs::write(unreleased_notes(root), "## Adopters\n\n- Note.\n").unwrap();
        merge_unreleased(root, &notes).unwrap();
        assert_eq!(
            fs::read_to_string(&notes).unwrap(),
            "# cuenv 1.0.0\n\n## Adopters\n\n- Note.\n\n## Deprecations\n\nNone.\n"
        );
    }
}
