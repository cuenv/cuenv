//! Source file identifiers, byte spans, and line/column source maps.

use std::fmt;

use memchr::memchr_iter;
use rustc_hash::FxHashMap;

/// Compact identifier for a source file tracked by a [`SourceMap`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub u32);

impl FileId {
    /// Sentinel identifier representing an unknown or synthetic location.
    pub const DUMMY: Self = Self(u32::MAX);

    /// Creates a [`FileId`] from a raw `u32` index.
    #[inline]
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the underlying `u32` identifier.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Returns the index as `usize`.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Returns `true` if this is the dummy sentinel [`FileId::DUMMY`].
    #[inline]
    #[must_use]
    pub const fn is_dummy(self) -> bool {
        self.0 == u32::MAX
    }
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_dummy() {
            f.write_str("<dummy>")
        } else {
            write!(f, "file#{}", self.0)
        }
    }
}

/// Half-open byte range `[start, end)` within a [`FileId`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    /// The file.
    pub file: FileId,
    /// The start.
    pub start: u32,
    /// The end.
    pub end: u32,
}

impl Span {
    /// Creates a new [`Span`] in `file` covering `[start, end)`.
    #[inline]
    #[must_use]
    pub const fn new(file: FileId, start: u32, end: u32) -> Self {
        Self { file, start, end }
    }

    /// Returns a synthetic dummy span with no source file.
    #[inline]
    #[must_use]
    pub const fn dummy() -> Self {
        Self {
            file: FileId::DUMMY,
            start: 0,
            end: 0,
        }
    }

    /// Returns `true` if this span has no associated source file.
    #[inline]
    #[must_use]
    pub const fn is_dummy(self) -> bool {
        self.file.is_dummy()
    }

    /// Returns the byte length of the span.
    #[inline]
    #[must_use]
    pub const fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// Returns `true` if the span covers zero bytes.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.end <= self.start
    }

    /// Returns `true` if byte `offset` lies within `[self.start, self.end)`.
    #[inline]
    #[must_use]
    pub const fn contains_offset(self, offset: u32) -> bool {
        offset >= self.start && offset < self.end
    }

    /// Merges two spans from the same file into their minimal covering span.
    ///
    /// If either span is dummy, the non-dummy span is returned. If the spans
    /// originate from different files, `self` is returned unchanged.
    #[inline]
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        if self.is_dummy() {
            return other;
        }
        if other.is_dummy() {
            return self;
        }
        if self.file.0 != other.file.0 {
            return self;
        }
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self {
            file: self.file,
            start,
            end,
        }
    }
}

impl Default for Span {
    fn default() -> Self {
        Self::dummy()
    }
}

/// 1-based line and UTF-8 scalar column coordinates within a source file.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineCol {
    /// The line.
    pub line: u32,
    /// The col.
    pub col: u32,
}

impl LineCol {
    /// Creates a 1-based [`LineCol`].
    #[inline]
    #[must_use]
    pub const fn new(line: u32, col: u32) -> Self {
        Self { line, col }
    }
}

impl fmt::Display for LineCol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

/// Trait implemented by syntax/HIR nodes and diagnostics that carry a [`Span`].
pub trait Spanned {
    /// Returns the span.
    fn span(&self) -> Span;
}

impl Spanned for Span {
    #[inline]
    fn span(&self) -> Span {
        *self
    }
}

impl<T: Spanned + ?Sized> Spanned for &T {
    #[inline]
    fn span(&self) -> Span {
        (*self).span()
    }
}

impl<T> Spanned for (T, Span) {
    #[inline]
    fn span(&self) -> Span {
        self.1
    }
}

/// Read-only view of a single source file with precomputed line-start offsets.
pub trait SourceFile: Send + Sync {
    /// Returns the file's unique [`FileId`].
    fn id(&self) -> FileId;
    /// Returns the logical or filesystem path of the file.
    fn path(&self) -> &str;
    /// Returns the full UTF-8 source text.
    fn source(&self) -> &str;
    /// Returns sorted byte offsets where each line begins (always starting with `0`).
    fn line_starts(&self) -> &[u32];
    /// Computes the 1-based line and UTF-8 scalar column for a byte offset.
    fn line_col(&self, offset: u32) -> LineCol;

    /// Computes the 1-based line and byte column for a byte offset.
    fn byte_line_col(&self, offset: u32) -> LineCol {
        let starts = self.line_starts();
        let line_idx = starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1);
        LineCol::new(
            u32::try_from(line_idx).unwrap_or(u32::MAX) + 1,
            offset - starts[line_idx] + 1,
        )
    }

    /// Returns the number of lines in the file.
    fn line_count(&self) -> usize {
        self.line_starts().len()
    }

    /// Returns the source text of a 1-based line without its trailing newline.
    fn line_slice(&self, line_1based: u32) -> Option<&str> {
        if line_1based == 0 {
            return None;
        }
        let idx = (line_1based - 1) as usize;
        let starts = self.line_starts();
        let start = *starts.get(idx)? as usize;
        let end = starts
            .get(idx + 1)
            .map_or_else(|| self.source().len(), |&n| n as usize);
        let raw = &self.source()[start..end];
        Some(raw.trim_end_matches(['\r', '\n']))
    }
}

/// Repository of source files supporting static-dispatch hot-path lookups.
pub trait SourceMap: Send + Sync {
    /// The file type.
    type File: SourceFile;

    /// Registers a file in the source map and returns its assigned [`FileId`].
    fn add_file(&mut self, path: impl Into<String>, source: impl Into<String>) -> FileId;
    /// Looks up a file by its [`FileId`].
    fn get_file(&self, id: FileId) -> Option<&Self::File>;
    /// Looks up a [`FileId`] by path.
    fn file_by_path(&self, path: &str) -> Option<FileId>;
    /// Resolves `(file, byte_offset)` to 1-based [`LineCol`].
    fn lookup_line_col(&self, file: FileId, offset: u32) -> Option<LineCol>;
    /// Returns the source substring covered by `span`, if valid.
    fn slice(&self, span: Span) -> Option<&str>;
    /// Returns the number of files stored in the map.
    fn len(&self) -> usize;

    /// Returns `true` if no files have been added.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Cold-boundary object-safe projection over any [`SourceMap`].
pub trait DynSourceMap: Send + Sync {
    /// Returns the dyn file.
    fn dyn_file(&self, id: FileId) -> Option<&dyn SourceFile>;
    /// Returns the dyn file by path.
    fn dyn_file_by_path(&self, path: &str) -> Option<FileId>;
    /// Returns the dyn lookup line col.
    fn dyn_lookup_line_col(&self, file: FileId, offset: u32) -> Option<LineCol>;
    /// Returns the dyn slice.
    fn dyn_slice(&self, span: Span) -> Option<&str>;
    /// Returns the dyn len.
    fn dyn_len(&self) -> usize;
}

impl<M: SourceMap> DynSourceMap for M {
    #[inline]
    fn dyn_file(&self, id: FileId) -> Option<&dyn SourceFile> {
        self.get_file(id).map(|f| f as &dyn SourceFile)
    }

    #[inline]
    fn dyn_file_by_path(&self, path: &str) -> Option<FileId> {
        self.file_by_path(path)
    }

    #[inline]
    fn dyn_lookup_line_col(&self, file: FileId, offset: u32) -> Option<LineCol> {
        self.lookup_line_col(file, offset)
    }

    #[inline]
    fn dyn_slice(&self, span: Span) -> Option<&str> {
        self.slice(span)
    }

    #[inline]
    fn dyn_len(&self) -> usize {
        self.len()
    }
}

/// In-memory [`SourceFile`] using SIMD newline scanning and binary-search lookups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InMemorySourceFile {
    id: FileId,
    path: String,
    source: String,
    line_starts: Vec<u32>,
}

impl InMemorySourceFile {
    /// Constructs a new [`InMemorySourceFile`] and indexes its line starts.
    pub fn new(id: FileId, path: impl Into<String>, source: impl Into<String>) -> Self {
        let path = path.into();
        let source = source.into();
        assert!(
            source.len() < u32::MAX as usize,
            "source file '{}' exceeds 4 GiB byte-offset limit",
            path
        );
        let line_starts = compute_line_starts(&source);
        Self {
            id,
            path,
            source,
            line_starts,
        }
    }
}

impl SourceFile for InMemorySourceFile {
    #[inline]
    fn id(&self) -> FileId {
        self.id
    }

    #[inline]
    fn path(&self) -> &str {
        &self.path
    }

    #[inline]
    fn source(&self) -> &str {
        &self.source
    }

    #[inline]
    fn line_starts(&self) -> &[u32] {
        &self.line_starts
    }

    #[inline]
    fn line_col(&self, offset: u32) -> LineCol {
        let mut byte_pos = (offset as usize).min(self.source.len());
        while byte_pos > 0 && !self.source.is_char_boundary(byte_pos) {
            byte_pos -= 1;
        }
        let clamped = u32::try_from(byte_pos).unwrap_or(u32::MAX);
        let line_idx = self
            .line_starts
            .partition_point(|&start| start <= clamped)
            .saturating_sub(1);
        let line_start = self.line_starts[line_idx] as usize;
        let col = u32::try_from(self.source[line_start..byte_pos].chars().count())
            .unwrap_or(u32::MAX)
            + 1;
        LineCol::new(u32::try_from(line_idx).unwrap_or(u32::MAX) + 1, col)
    }
}

/// Default in-memory implementation of [`SourceMap`].
#[derive(Clone, Debug, Default)]
pub struct InMemorySourceMap {
    files: Vec<InMemorySourceFile>,
    path_index: FxHashMap<String, FileId>,
}

impl InMemorySourceMap {
    /// Creates an empty [`InMemorySourceMap`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Iterates over all registered source files in [`FileId`] order.
    #[must_use]
    pub fn files(&self) -> &[InMemorySourceFile] {
        &self.files
    }
}

impl SourceMap for InMemorySourceMap {
    type File = InMemorySourceFile;

    fn add_file(&mut self, path: impl Into<String>, source: impl Into<String>) -> FileId {
        let idx = self.files.len();
        assert!(
            idx < u32::MAX as usize,
            "too many source files in InMemorySourceMap"
        );
        let id = FileId::new(u32::try_from(idx).unwrap_or(u32::MAX));
        let path_str = path.into();
        self.path_index.insert(path_str.clone(), id);
        self.files
            .push(InMemorySourceFile::new(id, path_str, source));
        id
    }

    #[inline]
    fn get_file(&self, id: FileId) -> Option<&Self::File> {
        if id.is_dummy() {
            return None;
        }
        self.files.get(id.index())
    }

    #[inline]
    fn file_by_path(&self, path: &str) -> Option<FileId> {
        self.path_index.get(path).copied()
    }

    #[inline]
    fn lookup_line_col(&self, file: FileId, offset: u32) -> Option<LineCol> {
        self.get_file(file).map(|f| f.line_col(offset))
    }

    #[inline]
    fn slice(&self, span: Span) -> Option<&str> {
        let file = self.get_file(span.file)?;
        let start = span.start as usize;
        let end = span.end as usize;
        file.source().get(start..end)
    }

    #[inline]
    fn len(&self) -> usize {
        self.files.len()
    }
}

fn compute_line_starts(source: &str) -> Vec<u32> {
    let mut starts = Vec::with_capacity(1 + source.len() / 32);
    starts.push(0);
    for nl_idx in memchr_iter(b'\n', source.as_bytes()) {
        starts.push(u32::try_from(nl_idx + 1).unwrap_or(u32::MAX));
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sourcemap_binary_search_line_col_and_utf8() {
        let mut map = InMemorySourceMap::new();
        let src = "package demo\n\na: \"héllo\"\nb: 42\n";
        let fid = map.add_file("demo.cue", src);
        assert_eq!(map.len(), 1);
        assert!(!map.is_empty());
        assert_eq!(map.file_by_path("demo.cue"), Some(fid));
        assert_eq!(map.file_by_path("missing.cue"), None);

        // Line 1: "package demo\n" (bytes 0..13)
        assert_eq!(map.lookup_line_col(fid, 0), Some(LineCol::new(1, 1)));
        assert_eq!(map.lookup_line_col(fid, 8), Some(LineCol::new(1, 9)));
        // Line 2: "\n" (byte 13)
        assert_eq!(map.lookup_line_col(fid, 13), Some(LineCol::new(2, 1)));
        // Line 3: "a: \"héllo\"\n" starts at byte 14
        assert_eq!(map.lookup_line_col(fid, 14), Some(LineCol::new(3, 1)));
        // 'é' is 2 bytes at offset 19..21; offset 21 is 'l' (char col 7: a,:, ,",h,é,l -> 1-based 7)
        let l_offset = u32::try_from(src.find("llo").unwrap()).unwrap_or(u32::MAX);
        assert_eq!(map.lookup_line_col(fid, l_offset), Some(LineCol::new(3, 7)));
        // Mid-UTF-8 byte offset clamps safely back to char boundary without panicking
        let e_acute_offset = u32::try_from(src.find('é').unwrap()).unwrap_or(u32::MAX);
        assert_eq!(
            map.lookup_line_col(fid, e_acute_offset + 1),
            Some(LineCol::new(3, 6))
        );

        let file = map.get_file(fid).unwrap();
        assert_eq!(file.line_slice(1), Some("package demo"));
        assert_eq!(file.line_slice(2), Some(""));
        assert_eq!(file.line_slice(3), Some("a: \"héllo\""));
        assert_eq!(file.line_slice(4), Some("b: 42"));
        assert_eq!(file.line_slice(0), None);
        assert_eq!(file.line_slice(10), None);

        // Clamp past EOF
        assert_eq!(map.lookup_line_col(fid, 9999), Some(LineCol::new(5, 1)));
    }

    #[test]
    fn span_merge_and_dyn_sourcemap() {
        let mut map = InMemorySourceMap::new();
        let f1 = map.add_file("a.cue", "foo: 1\n");
        let f2 = map.add_file("b.cue", "bar: 2\n");

        let s1 = Span::new(f1, 0, 3);
        let s2 = Span::new(f1, 5, 6);
        let merged = s1.merge(s2);
        assert_eq!(merged, Span::new(f1, 0, 6));
        assert_eq!(map.slice(merged), Some("foo: 1"));
        assert!(merged.contains_offset(0));
        assert!(!merged.contains_offset(6));

        // Different files keep lhs; dummy yields non-dummy
        assert_eq!(s1.merge(Span::new(f2, 0, 3)), s1);
        assert_eq!(Span::dummy().merge(s2), s2);
        assert_eq!(s1.merge(Span::dummy()), s1);

        let dyn_map: &dyn DynSourceMap = &map;
        assert_eq!(dyn_map.dyn_len(), 2);
        assert_eq!(dyn_map.dyn_slice(s1), Some("foo"));
        assert_eq!(dyn_map.dyn_file_by_path("b.cue"), Some(f2));

        let mut crlf_map = InMemorySourceMap::new();
        let f_crlf = crlf_map.add_file("crlf.cue", "a: 1\r\nb: 2\r\n");
        let file = crlf_map.get_file(f_crlf).unwrap();
        assert_eq!(file.line_slice(1), Some("a: 1"));
        assert_eq!(file.line_slice(2), Some("b: 2"));
        assert_eq!(
            crlf_map.lookup_line_col(f_crlf, 6),
            Some(LineCol::new(2, 1))
        );
    }
}
