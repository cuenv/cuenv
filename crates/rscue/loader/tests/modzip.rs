//! Tests.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rscue_core::vfs::FileMetadata;
use rscue_core::{DirEntry, FileSystem, MemoryFileSystem, OsFileSystem, VfsError};
use rscue_loader::modzip::{self, CheckedFiles, File};
use sha2::{Digest, Sha256};

const MODULE: &str = "module: \"example.com/gold@v0\"\nlanguage: version: \"v0.18.0\"\n";

const TINY: [(&str, &str); 6] = [
    ("z/日.cue", "x: 1\n"),
    ("a", "abc\n"),
    ("cue.mod/module.cue", MODULE),
    ("café", ""),
    ("a-dir/b", "b\n"),
    ("A file", "space"),
];

#[test]
fn raw_level_five_matches_go_for_empty_input() {
    assert_eq!(
        modzip::flate::deflate(b""),
        include_bytes!("testdata/modzip/empty.deflate")
    );
}

#[test]
fn raw_level_five_matches_go_across_block_and_window_boundaries() {
    for (name, data) in corpora() {
        let expected = match name {
            "repeat" => include_str!("testdata/modzip/repeat.deflate.sha256"),
            "random64k" => include_str!("testdata/modzip/random64k.deflate.sha256"),
            "random1m" => include_str!("testdata/modzip/random1m.deflate.sha256"),
            "mixed" => include_str!("testdata/modzip/mixed.deflate.sha256"),
            _ => unreachable!(),
        };
        assert_eq!(
            hex::encode(Sha256::digest(modzip::flate::deflate(&data))),
            expected.trim(),
            "{name}"
        );
    }
}

fn random(n: usize) -> Vec<u8> {
    random_words(0xc0ff_ee42)
        .take(n)
        .map(|word| u8::try_from(word & 0xff).unwrap_or(u8::MAX))
        .collect()
}

fn random_words(mut state: u32) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        Some(state)
    })
}

#[test]
fn create_matches_cue_when_the_final_block_can_reuse_huffman_tables() {
    let mut data: Vec<u8> = (0..32).collect();
    for distance in 4..30 {
        let chunk: Vec<u8> = (distance..2 * distance).map(|byte| byte % 32).collect();
        data.extend(chunk.repeat(2));
    }
    let weights = [
        [200, 180, 160, 140, 100, 80, 60, 40],
        [12; 8],
        [4; 8],
        [1; 8],
    ];
    let symbols: Vec<_> = weights
        .into_iter()
        .flatten()
        .enumerate()
        .flat_map(|(symbol, weight)| {
            std::iter::repeat_n(u8::try_from(symbol & 0xff).unwrap_or(u8::MAX), weight)
        })
        .collect();
    let mut words = random_words(1);
    while data.len() < 65_535 {
        let chunk: Vec<_> = (&mut words)
            .take(16)
            .map(|word| symbols[word as usize % symbols.len()])
            .collect();
        data.extend_from_slice(&chunk);
        data.extend_from_slice(&chunk[..8]);
    }
    data.truncate(65_535);

    let mut words = random_words(2);
    for index in 0..45 {
        let repeated = (index..index + 4).map(|byte| byte % 8);
        data.extend(repeated.clone().chain(repeated));
        for (literal, word) in (0..4).zip(&mut words) {
            data.push(if index < 8 {
                16 + (index * 4 + literal) % 8
            } else {
                (word % 8) as u8
            });
        }
    }

    let fs = MemoryFileSystem::new().with_file(
        "cue.mod/module.cue",
        "module: \"example.com/test@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"self\"\n",
    );
    fs.add_file("f.bin", data);
    let mut zip = Vec::new();
    modzip::create_from_dir(&mut zip, &fs, Path::new(".")).unwrap();
    assert_eq!(
        hex::encode(Sha256::digest(zip)),
        "c50ec719478a7441314786d4fe8afee42c33718c9a0af04990817eda60a4855f",
    );
}

fn corpora() -> [(&'static str, Vec<u8>); 4] {
    let pattern = b"abcabc123XYZ\n";
    [
        ("repeat", pattern.repeat(100_000)),
        ("random64k", random(66_000)),
        ("random1m", random(1_100_000)),
        (
            "mixed",
            [random(66_000), pattern.repeat(12_000), random(70_000)].concat(),
        ),
    ]
}
#[test]
fn create_matches_go_for_tiny_files() {
    let fs = MemoryFileSystem::new();
    let files = TINY.map(|(path, contents)| {
        fs.add_file(path, contents);
        File {
            path,
            source: Path::new(path),
        }
    });
    let mut output = Vec::new();
    modzip::create(&mut output, &fs, &files).unwrap();
    assert_eq!(output, include_bytes!("testdata/modzip/tiny.zip"));
}

#[test]
fn raw_level_five_matches_go_for_tiny_input() {
    assert_eq!(
        modzip::flate::deflate(b"abc\n"),
        include_bytes!("testdata/modzip/tiny.deflate")
    );
}

#[test]
fn create_matches_go_for_large_corpora() {
    for (name, data) in corpora() {
        let fs = MemoryFileSystem::new().with_file("cue.mod/module.cue", MODULE);
        fs.add_file("data.bin", data);
        let files = list(&["cue.mod/module.cue", "data.bin"]);
        let mut output = Vec::new();
        modzip::create(&mut output, &fs, &files).unwrap();
        let expected = match name {
            "repeat" => include_str!("testdata/modzip/repeat.zip.sha256"),
            "random64k" => include_str!("testdata/modzip/random64k.zip.sha256"),
            "random1m" => include_str!("testdata/modzip/random1m.zip.sha256"),
            "mixed" => include_str!("testdata/modzip/mixed.zip.sha256"),
            _ => unreachable!(),
        };
        assert_eq!(
            hex::encode(Sha256::digest(output)),
            expected.trim(),
            "{name}"
        );
    }
}

#[test]
fn create_matches_go_when_entry_count_requires_zip64() {
    let fs = MemoryFileSystem::new().with_file("cue.mod/module.cue", MODULE);
    let mut paths = vec!["cue.mod/module.cue".to_owned()];
    for i in (1..=65_535).rev() {
        let path = format!("nested/f{i:05}");
        fs.add_file(&path, b"");
        paths.push(path);
    }
    let paths: Vec<_> = paths.iter().map(String::as_str).collect();
    let mut output = Vec::new();
    modzip::create(&mut output, &fs, &list(&paths)).unwrap();
    assert_eq!(
        hex::encode(Sha256::digest(output)),
        include_str!("testdata/modzip/many.zip.sha256").trim()
    );
}

#[test]
fn create_rejects_empty_input_with_go_error() {
    let mut output = Vec::new();
    let err = modzip::create(&mut output, &MemoryFileSystem::new(), &[]).unwrap_err();
    assert_eq!(
        err.to_string(),
        include_str!("testdata/modzip/empty-module.txt").trim_end()
    );
    assert_eq!(output, [] as [u8; 0]);
}

const DIRECTORY_EXTRAS: [(&str, &str); 12] = [
    (".git/config", "ignore"),
    ("z/.hg/foo", "ignore"),
    (".svn/foo", "ignore"),
    (".bzr/foo", "ignore"),
    ("sub/cue.mod/module.cue", "ignore"),
    ("sub/data", "ignore"),
    ("a-dir/vendor/keep", "keep"),
    ("cue.mod/vendor/deep/data", "ignore"),
    ("cue.mod/local-module.cue", "ignore"),
    (".hg_archival.txt", "ignore"),
    ("cue.mod/pkg/keep", "keep"),
    (".gitignore", "keep"),
];

#[test]
fn create_from_dir_matches_go_using_memory_filesystem() {
    let fs = MemoryFileSystem::new();
    for (path, data) in TINY.into_iter().chain(DIRECTORY_EXTRAS) {
        fs.add_file(Path::new("tree").join(path), data);
    }
    fs.add_dir("tree/empty");
    let mut output = Vec::new();
    modzip::create_from_dir(&mut output, &fs, Path::new("tree")).unwrap();
    assert_eq!(output, include_bytes!("testdata/modzip/directory.zip"));
}

#[test]
#[cfg(unix)]
fn directory_walk_matches_go_report_and_skips_symlinks() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, data) in TINY.into_iter().chain(DIRECTORY_EXTRAS) {
        let dest = root.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(dest, data).unwrap();
    }
    std::fs::create_dir(root.join("empty")).unwrap();
    symlink("missing", root.join("broken-link")).unwrap();
    symlink("a", root.join("link")).unwrap();
    symlink("a-dir", root.join("dir-link")).unwrap();

    let mut output = Vec::new();
    modzip::create_from_dir(&mut output, &OsFileSystem, root).unwrap();
    assert_eq!(output, include_bytes!("testdata/modzip/directory.zip"));
    let mut checked = modzip::check_dir(&OsFileSystem, root).unwrap();
    let relative = |path: &str| {
        Path::new(path)
            .strip_prefix(root)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    for path in &mut checked.valid {
        *path = relative(path);
    }
    for issue in &mut checked.omitted {
        issue.path = relative(&issue.path);
    }
    assert_eq!(
        report(&checked),
        include_str!("testdata/modzip/directory-check.txt")
    );
}

#[test]
fn check_files_matches_go_validation_and_omission_errors() {
    let paths = [
        "cue.mod/module.cue",
        "bad//path",
        "/abs",
        "NUL.txt",
        "bad?.txt",
        "Cue.Mod/x",
        "cue.mod/Module.cue",
        "foo/K.cue",
        "foo/\u{212A}.cue",
        "İ.cue",
        "i.cue",
        "repeat",
        "repeat",
        "repeat",
        "FOO/x",
        "node/child",
        "node",
        "sub/CuE.mOd/module.cue",
        "sub/file",
        "cue.mod/vendor/v",
        ".git/config",
        ".hg_archival.txt",
        "cue.mod/local-module.cue",
        "link",
        "pipe",
        "LICENSE",
    ];
    let entries = [
        ("link", FileMetadata::Symlink),
        ("pipe", FileMetadata::Other),
        ("LICENSE", file_size(16_777_217)),
    ];
    let fs = MetadataFs::stat_only(&entries);
    assert_eq!(
        report(&modzip::check_files(&fs, &list(&paths))),
        include_str!("testdata/modzip/invalid.txt")
    );
}

#[test]
fn check_files_matches_go_at_size_limits() {
    let paths = ["cue.mod/module.cue", "LICENSE", "large"];
    let entries = [
        ("cue.mod/module.cue", file_size(16_777_216)),
        ("LICENSE", file_size(16_777_216)),
        ("large", file_size(490_733_568)),
    ];
    let exact_limit = MetadataFs::stat_only(&entries);
    assert_eq!(
        report(&modzip::check_files(&exact_limit, &list(&paths))),
        include_str!("testdata/modzip/limit.txt")
    );
    let entries = [
        ("cue.mod/module.cue", file_size(16_777_217)),
        ("large", file_size(524_288_000)),
    ];
    let oversized = MetadataFs::stat_only(&entries);
    assert_eq!(
        report(&modzip::check_files(
            &oversized,
            &list(&["cue.mod/module.cue", "large"])
        )),
        include_str!("testdata/modzip/size.txt")
    );
}

fn list<'a>(paths: &[&'a str]) -> Vec<File<'a>> {
    paths
        .iter()
        .map(|&path| File {
            path,
            source: Path::new(path),
        })
        .collect()
}

fn report(checked: &CheckedFiles) -> String {
    let mut out = String::new();
    for path in &checked.valid {
        writeln!(out, "valid {path}").unwrap();
    }
    for issue in &checked.omitted {
        writeln!(out, "omitted {issue}").unwrap();
    }
    for issue in &checked.invalid {
        writeln!(out, "invalid {issue}").unwrap();
    }
    if let Some(err) = &checked.size_error {
        writeln!(out, "size {err}").unwrap();
    }
    if let Some(err) = &checked.no_mod_error {
        writeln!(out, "module {err}").unwrap();
    }
    if let Some(err) = checked.error() {
        writeln!(out, "error {err}").unwrap();
    }
    out
}

const fn file_size(len: u64) -> FileMetadata {
    FileMetadata::File { len }
}

// CheckFiles must never open files, including those with out-of-limit declared sizes.
struct MetadataFs<'a> {
    entries: &'a [(&'a str, FileMetadata)],
    contents: Option<MemoryFileSystem>,
}

impl<'a> MetadataFs<'a> {
    fn stat_only(entries: &'a [(&'a str, FileMetadata)]) -> Self {
        Self {
            entries,
            contents: None,
        }
    }
}

impl FileSystem for MetadataFs<'_> {
    fn symlink_metadata(&self, path: &Path) -> Result<FileMetadata, VfsError> {
        Ok(self
            .entries
            .iter()
            .find_map(|(name, meta)| (path == Path::new(name)).then_some(*meta))
            .unwrap_or(file_size(0)))
    }

    fn read_to_string(&self, _: &Path) -> Result<String, VfsError> {
        unreachable!()
    }

    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, VfsError> {
        self.contents
            .as_ref()
            .expect("CheckFiles must not open files")
            .read_bytes(path)
    }

    fn exists(&self, _: &Path) -> bool {
        unreachable!()
    }

    fn is_dir(&self, _: &Path) -> bool {
        unreachable!()
    }

    fn read_dir(&self, _: &Path) -> Result<Vec<DirEntry>, VfsError> {
        unreachable!()
    }

    fn canonicalize(&self, _: &Path) -> Result<PathBuf, VfsError> {
        unreachable!()
    }
}

#[test]
fn create_from_dir_matches_the_zip_layer_published_by_cue() {
    let fs = MemoryFileSystem::new()
        .with_file(
            "cue.mod/module.cue",
            format!("{MODULE}source: kind: \"self\"\n"),
        )
        .with_file("main.cue", "package gold\n\nmessage: \"same bytes\"\n");
    let mut output = Vec::new();
    modzip::create_from_dir(&mut output, &fs, Path::new(".")).unwrap();
    assert_eq!(output, include_bytes!("testdata/modzip/published.zip"));
}

#[test]
fn create_matches_go_when_a_file_exceeds_its_declared_size() {
    let fs = MetadataFs {
        entries: &[("z", file_size(1)), ("a", file_size(13))],
        contents: Some(
            MemoryFileSystem::new()
                .with_file("a", "previous file")
                .with_file("z", "grew")
                .with_file("cue.mod/module.cue", ""),
        ),
    };
    let mut output = Vec::new();
    let err =
        modzip::create(&mut output, &fs, &list(&["a", "z", "cue.mod/module.cue"])).unwrap_err();
    assert_eq!(
        format!("{err}\nbytes written: {}\n", output.len()),
        include_str!("testdata/modzip/changed.txt"),
    );
}
