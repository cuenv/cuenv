//! The files a Nix flake or a devenv shell reads, as far as its text says.
//!
//! Activating a development shell evaluates `flake.nix` (or `devenv.nix`),
//! and that evaluation reads every file the expression names: a path
//! literal such as `./nix/shell.nix` or `./.`, whatever such a file imports,
//! and, for a flake, any input that is a local path. A change to one of them
//! changes the shell and so every task that runs in it, though no task
//! declares the file as an input.
//!
//! Nothing here evaluates Nix. The text of each file is read for the path
//! literals in its code, strings and comments left out, and each `.nix` file
//! or directory a literal names is read the same way. What the text cannot
//! say, a path built at evaluation time or a flake input from a local path,
//! is reported as unknown, never guessed: the caller must then treat the
//! shell as reading anything.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

/// The most `.nix` files read for one shell. A shell made of more is not
/// worth reasoning about: it is reported as unknown.
const MAX_FILES: usize = 500;

/// What a shell reads.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NixReads {
    /// Files, and directories with everything beneath them, relative to the
    /// root of the checkout. The root itself is the empty path.
    pub paths: BTreeSet<PathBuf>,
    /// Why the files cannot be listed, when they cannot.
    pub unknown: Option<String>,
}

impl NixReads {
    fn unknown(&mut self, reason: impl Into<String>) {
        self.unknown.get_or_insert_with(|| reason.into());
    }

    fn reads_everything(&self) -> bool {
        self.paths.contains(Path::new(""))
    }
}

/// What the flakes in `directories` read, each directory relative to the
/// root of the checkout `root`. A directory without a `flake.nix` reads
/// nothing.
#[must_use]
pub fn flakes(root: &Path, directories: &[PathBuf]) -> NixReads {
    let starts: Vec<PathBuf> = directories
        .iter()
        .map(|directory| directory.join("flake.nix"))
        .collect();
    scan(root, &starts)
}

/// What the devenv shell in `directory` reads: `devenv.nix`, the local files
/// `devenv.yaml` imports, and what those read.
#[must_use]
pub fn devenv(root: &Path, directory: &Path) -> NixReads {
    let mut reads = scan(root, &[directory.join("devenv.nix")]);
    if let Ok(text) = std::fs::read_to_string(root.join(directory).join("devenv.yaml")) {
        for line in text.lines() {
            let line = line.trim();
            let url = line.split_once("url:").map_or("", |(_, url)| url.trim());
            if ["path:", "git+file:", "file:"]
                .iter()
                .any(|scheme| url.starts_with(scheme))
            {
                reads.unknown("a devenv input from a local path");
            }
            let Some(item) = line.strip_prefix("- ") else {
                continue;
            };
            let item = item.trim().trim_matches(['"', '\'']);
            if item.starts_with("./") || item.starts_with("../") {
                match relative_inside(directory, Path::new(item)) {
                    Some(path) => {
                        reads.paths.insert(path);
                    }
                    None => reads.unknown("a devenv import outside the checkout"),
                }
            }
        }
    }
    let imported: Vec<PathBuf> = reads.paths.iter().cloned().collect();
    let more = scan(root, &imported);
    reads.paths.extend(more.paths);
    if let Some(reason) = more.unknown {
        reads.unknown(reason);
    }
    reads
}

/// What the Nix files `starts` read, directly and through what they name.
fn scan(root: &Path, starts: &[PathBuf]) -> NixReads {
    let mut reads = NixReads::default();
    let mut queue: VecDeque<PathBuf> = starts.iter().cloned().collect();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    while let Some(file) = queue.pop_front() {
        if reads.reads_everything() {
            return reads;
        }
        if file.extension().is_none_or(|extension| extension != "nix") || !seen.insert(file.clone())
        {
            continue;
        }
        if seen.len() > MAX_FILES {
            reads.unknown("the shell is made of too many Nix files to list");
            return reads;
        }
        let text = match std::fs::read_to_string(root.join(&file)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                reads.unknown(format!("{} cannot be read: {error}", file.display()));
                continue;
            }
        };
        let directory = file.parent().unwrap_or_else(|| Path::new(""));
        let tokens = match Lexer::new(&text).tokens() {
            Ok(tokens) => tokens,
            Err(error) => {
                reads.unknown(format!("{} cannot be read as Nix: {error}", file.display()));
                continue;
            }
        };
        for finding in findings(&tokens) {
            match finding {
                Finding::Path(literal) => match resolve(directory, &literal) {
                    Ok(path) => {
                        enqueue(root, &path, &mut queue);
                        reads.paths.insert(path);
                    }
                    Err(reason) => reads.unknown(format!("{}: {reason}", file.display())),
                },
                Finding::Everything => {
                    reads.paths.insert(PathBuf::new());
                }
                Finding::Unknown(reason) => {
                    reads.unknown(format!("{}: {reason}", file.display()));
                }
            }
        }
    }
    reads
}

/// Queue the Nix files `path` is, or holds.
fn enqueue(root: &Path, path: &Path, queue: &mut VecDeque<PathBuf>) {
    let absolute = root.join(path);
    if absolute.is_dir() {
        let mut files = Vec::new();
        nix_files_under(root, path, &mut files);
        queue.extend(files);
    } else {
        queue.push_back(path.to_path_buf());
    }
}

fn nix_files_under(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root.join(directory)) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name();
        if name == ".git" || files.len() > MAX_FILES {
            continue;
        }
        let path = directory.join(&name);
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            nix_files_under(root, &path, files);
        } else if path.extension().is_some_and(|extension| extension == "nix") {
            files.push(path);
        }
    }
}

/// A path literal as a path relative to the root of the checkout.
fn resolve(directory: &Path, literal: &str) -> Result<PathBuf, String> {
    if literal.starts_with('~') {
        return Err("reads a file of the home directory".to_string());
    }
    if literal.starts_with('/') {
        return Err(format!("reads the absolute path {literal}"));
    }
    relative_inside(directory, Path::new(literal))
        .ok_or_else(|| format!("reads {literal}, which is outside the checkout"))
}

/// `relative` joined to `directory`, both relative to the root of the
/// checkout, with `.` and `..` resolved; `None` when it leaves the checkout
/// or is absolute.
pub(crate) fn relative_inside(directory: &Path, relative: &Path) -> Option<PathBuf> {
    let mut joined = directory.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => joined.push(part),
            Component::ParentDir => {
                if !joined.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(joined)
}

/// What the code of a Nix file says it reads.
#[derive(Debug, PartialEq, Eq)]
enum Finding {
    /// A path literal, as written.
    Path(String),
    /// The whole flake: `self` used as a value.
    Everything,
    /// Something the text cannot say.
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A path literal: `./x`, `../x`, `x/y`, `/abs`, `~/x`.
    Path(String),
    /// A path literal followed by an interpolation: `./x/${name}`.
    Dynamic,
    /// An identifier, attribute path or number.
    Word(String),
    /// The literal text of a string.
    Text(String),
    /// The start and the end of an interpolation in a string.
    InterpolationStart,
    InterpolationEnd,
    Punctuation(char),
}

fn findings(tokens: &[Token]) -> Vec<Finding> {
    let mut found = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let previous = index.checked_sub(1).and_then(|before| tokens.get(before));
        let next = tokens.get(index + 1);
        match token {
            Token::Path(literal) => found.push(Finding::Path(literal.clone())),
            Token::Dynamic => found.push(Finding::Unknown(
                "reads a path built from an interpolation".to_string(),
            )),
            Token::Text(text) => {
                // A flake input's URL starts with its scheme; a string that
                // only mentions one, such as a Rust `std::path::Path` in a
                // script, is not an input.
                let url = text.trim();
                if ["path:", "git+file:", "tarball+file:", "file:"]
                    .iter()
                    .any(|scheme| url.starts_with(scheme))
                {
                    found.push(Finding::Unknown(
                        "a flake input comes from a local path".to_string(),
                    ));
                }
            }
            Token::Word(word) => {
                let is_source = word.starts_with("self.outPath")
                    || word.starts_with("self.sourceInfo")
                    || word.starts_with("inputs.self")
                    || (word == "self" && is_used_as_value(previous, next));
                if is_source {
                    found.push(Finding::Everything);
                } else if ["getFlake", "toPath", "storePath"]
                    .iter()
                    .any(|name| word.ends_with(name))
                {
                    found.push(Finding::Unknown(format!("calls {word}")));
                }
            }
            Token::InterpolationStart | Token::InterpolationEnd | Token::Punctuation(_) => {}
        }
    }
    found
}

/// Whether `self` is the flake's source, as in `src = self;` or
/// `self + "/x"`, and not the argument of `outputs = { self, ... }:`.
fn is_used_as_value(previous: Option<&Token>, next: Option<&Token>) -> bool {
    matches!(
        previous,
        Some(Token::Punctuation('=' | '+' | '(' | ':' | '?') | Token::InterpolationStart)
    ) || matches!(next, Some(Token::Punctuation('+')))
}

/// How far code runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extent {
    /// To the end of the text.
    Text,
    /// To the brace that closes an interpolation.
    Interpolation,
}

struct Lexer {
    chars: Vec<char>,
    position: usize,
}

fn is_path_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '+')
}

impl Lexer {
    fn new(text: &str) -> Self {
        Self {
            chars: text.chars().collect(),
            position: 0,
        }
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.position + offset).copied()
    }

    fn tokens(mut self) -> Result<Vec<Token>, String> {
        let mut tokens = Vec::new();
        self.code(&mut tokens, Extent::Text)?;
        Ok(tokens)
    }

    /// Lex code until the end of the text, or, inside an interpolation, the
    /// brace that closes it.
    fn code(&mut self, tokens: &mut Vec<Token>, extent: Extent) -> Result<(), String> {
        let mut depth = 0_usize;
        while let Some(character) = self.peek(0) {
            match character {
                character if character.is_whitespace() => self.position += 1,
                '#' => {
                    while self.peek(0).is_some_and(|next| next != '\n') {
                        self.position += 1;
                    }
                }
                '/' if self.peek(1) == Some('*') => self.block_comment()?,
                '"' => self.string(tokens)?,
                '\'' if self.peek(1) == Some('\'') => self.indented_string(tokens)?,
                '{' => {
                    depth += 1;
                    tokens.push(Token::Punctuation('{'));
                    self.position += 1;
                }
                '}' => {
                    self.position += 1;
                    if extent == Extent::Interpolation && depth == 0 {
                        return Ok(());
                    }
                    depth = depth.saturating_sub(1);
                    tokens.push(Token::Punctuation('}'));
                }
                character if is_path_character(character) || matches!(character, '/' | '~') => {
                    self.path_or_word(tokens);
                }
                other => {
                    tokens.push(Token::Punctuation(other));
                    self.position += 1;
                }
            }
        }
        if extent == Extent::Interpolation {
            return Err("an interpolation is not closed".to_string());
        }
        Ok(())
    }

    fn block_comment(&mut self) -> Result<(), String> {
        self.position += 2;
        while let Some(character) = self.peek(0) {
            if character == '*' && self.peek(1) == Some('/') {
                self.position += 2;
                return Ok(());
            }
            self.position += 1;
        }
        Err("a comment is not closed".to_string())
    }

    fn interpolation(&mut self, tokens: &mut Vec<Token>) -> Result<(), String> {
        self.position += 2;
        tokens.push(Token::InterpolationStart);
        self.code(tokens, Extent::Interpolation)?;
        tokens.push(Token::InterpolationEnd);
        Ok(())
    }

    fn string(&mut self, tokens: &mut Vec<Token>) -> Result<(), String> {
        self.position += 1;
        let mut text = String::new();
        while let Some(character) = self.peek(0) {
            match character {
                '"' => {
                    self.position += 1;
                    tokens.push(Token::Text(text));
                    return Ok(());
                }
                '\\' => {
                    self.position += 1;
                    if let Some(escaped) = self.peek(0) {
                        text.push(escaped);
                        self.position += 1;
                    }
                }
                '$' if self.peek(1) == Some('{') => self.interpolation(tokens)?,
                other => {
                    text.push(other);
                    self.position += 1;
                }
            }
        }
        Err("a string is not closed".to_string())
    }

    fn indented_string(&mut self, tokens: &mut Vec<Token>) -> Result<(), String> {
        self.position += 2;
        let mut text = String::new();
        while let Some(character) = self.peek(0) {
            match character {
                '\'' if self.peek(1) == Some('\'') && self.peek(2) == Some('\'') => {
                    text.push_str("''");
                    self.position += 3;
                }
                '\'' if self.peek(1) == Some('\'') && matches!(self.peek(2), Some('$' | '\\')) => {
                    self.position += 3;
                }
                '\'' if self.peek(1) == Some('\'') => {
                    self.position += 2;
                    tokens.push(Token::Text(text));
                    return Ok(());
                }
                '$' if self.peek(1) == Some('{') => self.interpolation(tokens)?,
                other => {
                    text.push(other);
                    self.position += 1;
                }
            }
        }
        Err("a string is not closed".to_string())
    }

    /// A path literal, `PATH_CHAR* ('/' PATH_CHAR+)+` as Nix lexes it (`~`
    /// first for the home directory), or else an identifier or a number.
    fn path_or_word(&mut self, tokens: &mut Vec<Token>) {
        let start = self.position;
        if self.peek(0) == Some('~') && self.peek(1) == Some('/') {
            self.position += 1;
        }
        while self.peek(0).is_some_and(is_path_character) {
            self.position += 1;
        }
        let mut segments = 0_usize;
        while self.peek(0) == Some('/') && self.peek(1).is_some_and(is_path_character) {
            self.position += 1;
            while self.peek(0).is_some_and(is_path_character) {
                self.position += 1;
            }
            segments += 1;
        }
        if self.position == start {
            tokens.push(Token::Punctuation(self.chars[start]));
            self.position += 1;
            return;
        }
        let text: String = self.chars[start..self.position].iter().collect();
        let in_angle_brackets = start > 0 && self.chars[start - 1] == '<';
        if segments == 0 || in_angle_brackets {
            // A lone `/` or `~` is an operator or a stray character.
            tokens.push(if text == "~" {
                Token::Punctuation('~')
            } else {
                Token::Word(text)
            });
            return;
        }
        let dynamic =
            self.peek(0) == Some('/') && self.peek(1) == Some('$') && self.peek(2) == Some('{');
        tokens.push(Token::Path(text));
        if dynamic {
            tokens.push(Token::Dynamic);
            self.position += 1;
        }
    }
}

#[cfg(test)]
#[path = "nix_reads_tests.rs"]
mod tests;
