//! Parser and materializer for `golang.org/x/tools/txtar` archives and CUE
//! `testdata/*.txtar` directive headers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rscue_core::vfs::MemoryFileSystem;
use thiserror::Error;

/// Error returned while reading or parsing a `txtar` archive.
#[derive(Debug, Error)]
pub enum TxtarError {
    #[error("failed to read txtar archive at '{}': {source}", path.display())]
    /// The io variant.
    Io {
        /// The path.
        path: PathBuf,
        #[source]
        /// The source.
        source: std::io::Error,
    },
    #[error("invalid txtar marker line {line}: {reason}")]
    /// The invalid marker variant.
    InvalidMarker {
        /// The line.
        line: usize,
        /// The reason.
        reason: String,
    },
}

/// Single named file section inside a [`TxtarArchive`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxtarFile {
    /// The name.
    pub name: String,
    /// The data.
    pub data: String,
}

/// Structured directives parsed from the comment header of CUE `testdata/*.txtar` files.
///
/// Per `cue/testdata/readme.md`:
/// - `#key: value` sets a named metadata entry (e.g. `#name: ...`).
/// - `#flag` (where `#` is immediately followed by an ASCII alphanumeric char) sets a boolean flag
///   (e.g. `#evalPartial`, `#evalFull`, `#skip`, `#skip-eval`, `#todo-eval`).
/// - `# ...` (followed by space or end-of-line) is a plain comment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TxtarDirectives {
    /// The flags.
    pub flags: Vec<String>,
    /// The key values.
    pub key_values: BTreeMap<String, String>,
}

impl TxtarDirectives {
    /// Returns `true` if boolean flag `name` (without leading `#`) is present.
    #[must_use]
    pub fn has_flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }

    /// Returns the value for `#<key>: <value>`, if present.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.key_values.get(key).map(String::as_str)
    }

    /// Returns `true` if this archive should be skipped for `runner_name` (`#skip` or `#skip-<runner>`).
    #[must_use]
    pub fn is_skipped_for(&self, runner_name: &str) -> bool {
        if self.has_flag("skip") || self.key_values.contains_key("skip") {
            return true;
        }
        let targeted = format!("skip-{runner_name}");
        self.has_flag(&targeted) || self.key_values.contains_key(&targeted)
    }

    /// Returns `true` if this archive is marked `#todo-<runner>` or `#todo`.
    #[must_use]
    pub fn is_todo_for(&self, runner_name: &str) -> bool {
        if self.has_flag("todo") || self.key_values.contains_key("todo") {
            return true;
        }
        let targeted = format!("todo-{runner_name}");
        self.has_flag(&targeted) || self.key_values.contains_key(&targeted)
    }
}

/// Parsed `txtar` archive consisting of a header comment, CUE directives, and file sections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TxtarArchive {
    /// The comment.
    pub comment: String,
    /// The files.
    pub files: Vec<TxtarFile>,
    /// The directives.
    pub directives: TxtarDirectives,
}

impl TxtarArchive {
    /// Parses a `txtar` archive from raw UTF-8 text using `golang.org/x/tools/txtar` rules.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut comment = String::new();
        let mut files: Vec<TxtarFile> = Vec::new();
        let mut current_name: Option<String> = None;
        let mut current_body = String::new();

        for raw_line in input.split_inclusive('\n') {
            if let Some(name) = parse_marker_line(raw_line) {
                if let Some(prev_name) = current_name.take() {
                    files.push(TxtarFile {
                        name: prev_name,
                        data: fix_trailing_newline(std::mem::take(&mut current_body)),
                    });
                }
                current_name = Some(name.to_string());
            } else if current_name.is_some() {
                current_body.push_str(raw_line);
            } else {
                comment.push_str(raw_line);
            }
        }

        if let Some(last_name) = current_name.take() {
            files.push(TxtarFile {
                name: last_name,
                data: fix_trailing_newline(current_body),
            });
        }

        let comment = fix_trailing_newline(comment);
        let directives = parse_directives(&comment);

        Self {
            comment,
            files,
            directives,
        }
    }

    /// Loads and parses a `txtar` file from disk.
    ///
    /// # Errors
    ///
    /// Returns an error if from path fails.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, TxtarError> {
        let path_ref = path.as_ref();
        let raw = std::fs::read_to_string(path_ref).map_err(|source| TxtarError::Io {
            path: path_ref.to_path_buf(),
            source,
        })?;
        Ok(Self::parse(&raw))
    }

    /// Returns the file section with exact name `name`, if present.
    #[must_use]
    pub fn file(&self, name: &str) -> Option<&TxtarFile> {
        self.files.iter().find(|f| f.name == name)
    }

    /// Returns the content of section `name`, if present.
    #[must_use]
    pub fn section(&self, name: &str) -> Option<&str> {
        self.file(name).map(|f| f.data.as_str())
    }

    /// Iterates over all `.cue` input files in the archive (excluding `out/*` golden sections).
    pub fn cue_files(&self) -> impl Iterator<Item = &TxtarFile> {
        self.files.iter().filter(|f| {
            !f.name.starts_with("out/")
                && std::path::Path::new(&f.name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
        })
    }

    /// Returns the CLI target for this archive's original file layout.
    #[must_use]
    pub fn cli_target(&self) -> String {
        let mut files = self.cue_files();
        match (files.next(), files.next()) {
            (Some(file), None) if self.file("cue.mod/module.cue").is_none() => {
                format!("./{}", file.name)
            }
            _ => ".".to_string(),
        }
    }

    /// Iterates over all input files (non-`out/*`, non-`stdin`/`stdout`/`stderr`).
    pub fn input_files(&self) -> impl Iterator<Item = &TxtarFile> {
        self.files.iter().filter(|f| {
            !f.name.starts_with("out/") && !matches!(f.name.as_str(), "stdin" | "stdout" | "stderr")
        })
    }

    /// Returns golden output section content for `out/<section>` (or exact name).
    #[must_use]
    pub fn golden_out(&self, section: &str) -> Option<&str> {
        if let Some(exact) = self.section(section) {
            return Some(exact);
        }
        let prefixed = if section.starts_with("out/") {
            section.to_string()
        } else {
            format!("out/{section}")
        };
        self.section(&prefixed)
    }

    /// Materializes all input files into a [`MemoryFileSystem`] under `root`.
    pub fn materialize_into_vfs(&self, root: &Path, fs: &MemoryFileSystem) {
        fs.add_dir(root);
        for file in self.input_files() {
            let target = root.join(&file.name);
            fs.add_file(target, file.data.as_bytes());
        }
    }

    /// Formats the archive back into canonical `txtar` text.
    #[must_use]
    pub fn format(&self) -> String {
        let mut out = String::new();
        out.push_str(&fix_trailing_newline(self.comment.clone()));
        for file in &self.files {
            out.push_str("-- ");
            out.push_str(&file.name);
            out.push_str(" --\n");
            out.push_str(&fix_trailing_newline(file.data.clone()));
        }
        out
    }
}

/// Discovers and parses every `*.txtar` file under `dir` recursively in sorted path order.
///
/// # Errors
///
/// Returns an error if load txtar dir fails.
pub fn load_txtar_dir(dir: &Path) -> Result<Vec<(PathBuf, TxtarArchive)>, TxtarError> {
    let mut paths = Vec::new();
    collect_txtar_paths(dir, &mut paths)?;
    paths.sort();

    let mut archives = Vec::with_capacity(paths.len());
    for path in paths {
        let archive = TxtarArchive::from_path(&path)?;
        archives.push((path, archive));
    }
    Ok(archives)
}

fn collect_txtar_paths(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), TxtarError> {
    let entries = std::fs::read_dir(dir).map_err(|source| TxtarError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| TxtarError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_txtar_paths(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("txtar") {
            out.push(path);
        }
    }
    Ok(())
}

/// Matches Go `txtar.isMarker`: line starts with `-- ` and ends with ` --` (ignoring trailing `\r?\n`).
fn parse_marker_line(raw_line: &str) -> Option<&str> {
    let trimmed = raw_line.trim_end_matches(['\r', '\n']);
    let inner = trimmed.strip_prefix("-- ")?.strip_suffix(" --")?;
    let name = inner.trim();
    if name.is_empty() {
        return None;
    }
    Some(name)
}

fn fix_trailing_newline(mut s: String) -> String {
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

fn parse_directives(comment: &str) -> TxtarDirectives {
    let mut directives = TxtarDirectives::default();
    for raw_line in comment.lines() {
        let line = raw_line.trim_end_matches('\r');
        let Some(rest) = line.strip_prefix('#') else {
            continue;
        };
        let Some(first) = rest.chars().next() else {
            continue;
        };
        if !first.is_ascii_alphanumeric() {
            continue;
        }
        if let Some((key, val)) = rest.split_once(':') {
            directives
                .key_values
                .insert(key.trim().to_string(), val.trim().to_string());
        } else {
            directives.flags.push(rest.trim().to_string());
        }
    }
    directives
}

#[cfg(test)]
mod tests {
    use super::*;
    use rscue_core::vfs::FileSystem;

    #[test]
    fn parse_txtar_sections_directives_and_vfs() {
        let sample = "\
# Comment line
#
#name: basic example
#evalPartial
#skip-legacy
-- cue.mod/module.cue --
module: \"example.com/demo\"
-- in.cue --
package demo

a: 1
b: \"hi\"
-- stdin --
hello
-- out/eval --
a: 1
b: \"hi\"
-- stdout --
ok
-- stderr --
";
        let arc = TxtarArchive::parse(sample);
        assert_eq!(arc.directives.get("name"), Some("basic example"));
        assert!(arc.directives.has_flag("evalPartial"));
        assert!(arc.directives.is_skipped_for("legacy"));
        assert!(!arc.directives.is_skipped_for("eval"));
        assert_eq!(arc.cue_files().count(), 2);
        assert_eq!(arc.input_files().count(), 2);
        assert_eq!(arc.section("stdin"), Some("hello\n"));
        assert_eq!(arc.golden_out("eval"), Some("a: 1\nb: \"hi\"\n"));
        assert_eq!(arc.section("stdout"), Some("ok\n"));
        assert_eq!(arc.section("stderr"), Some(""));

        let fs = MemoryFileSystem::new();
        arc.materialize_into_vfs(Path::new("/work"), &fs);
        assert_eq!(
            fs.read_to_string(Path::new("/work/in.cue")).unwrap(),
            "package demo\n\na: 1\nb: \"hi\"\n"
        );
        assert!(fs.exists(Path::new("/work/cue.mod/module.cue")));
        assert!(!fs.exists(Path::new("/work/out/eval")));

        // Round-trip stability
        let formatted = arc.format();
        assert_eq!(TxtarArchive::parse(&formatted), arc);
    }

    #[test]
    fn parse_real_cue_testdata_corpus_if_present() {
        let testdata = Path::new("/home/antigravity/fixtures/cue/cue/testdata");
        if !testdata.exists() {
            return;
        }
        let archives = load_txtar_dir(testdata).expect("should parse all CUE testdata txtars");
        assert!(
            archives.len() >= 300,
            "expected >= 300 txtar archives in CUE testdata, found {}",
            archives.len()
        );
        let with_files = archives
            .iter()
            .filter(|(_, arc)| !arc.files.is_empty())
            .count();
        assert!(
            with_files >= 300,
            "expected >= 300 txtar archives with sections in CUE testdata, found {with_files}"
        );
        for (path, arc) in &archives {
            if arc.files.is_empty() {
                assert!(
                    !arc.comment.is_empty(),
                    "empty txtar '{}' has neither sections nor comment",
                    path.display()
                );
            }
        }
    }
}
