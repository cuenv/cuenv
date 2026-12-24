//! Verified on-disk cache entries for tools that are unpacked into cuenv's
//! cache: GitHub release assets, URL downloads and OCI image files.
//!
//! An entry lives at `<cache>/<provider>/<tool>/<version>/<fingerprint>/`,
//! where the fingerprint covers everything that decides what the files are:
//! the provider and its source (repository, tag, asset and extraction rules,
//! or URL, or image and path), the platform and the version. Two sources, or
//! two platforms sharing one cache directory, never share an entry.
//!
//! Finding the files is not enough to trust them. A fetch writes a marker
//! last, naming the fingerprint and every file it produced with its size and
//! whether it must be executable. A cache hit needs the marker, and every
//! file in it to still be a regular file (not a link, a directory or a link
//! below the entry) of the recorded size, executable where it has to be. A
//! partial extraction, a file replaced by a directory or a link, a stripped
//! executable bit, or files left by another source all miss and are fetched
//! again.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use cuenv_manifest::tools::ToolSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// File recording what a fetch produced.
const MARKER: &str = ".cuenv-tool-cache.json";

/// Bump to leave entries written by an earlier layout unused.
const LAYOUT: u32 = 1;

/// Characters of the fingerprint used for the directory name.
const DIRECTORY_FINGERPRINT_LENGTH: usize = 16;

/// What identifies a cache entry.
#[derive(Debug, Clone, Copy)]
pub struct ToolCacheKey<'key> {
    /// The cache root (`ToolOptions::cache_dir`).
    pub cache_root: &'key Path,
    /// Tool name.
    pub name: &'key str,
    /// Tool version.
    pub version: &'key str,
    /// The platform key, as the lockfile spells it (`darwin-arm64`).
    pub platform: &'key str,
    /// Where the files come from.
    pub source: &'key ToolSource,
}

/// A file a fetch produced inside an entry.
#[derive(Debug, Clone, Copy)]
pub struct ProducedFile<'file> {
    /// Absolute path of the file, inside [`ToolCacheEntry::dir`].
    pub path: &'file Path,
    /// Whether it has to be executable.
    pub executable: bool,
}

/// One cache entry: a directory and what must be true of it to be used.
#[derive(Debug, Clone)]
pub struct ToolCacheEntry {
    dir: PathBuf,
    fingerprint: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    layout: u32,
    fingerprint: String,
    /// The registry digest an OCI image tag resolved to when it was pulled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_digest: Option<String>,
    files: Vec<MarkedFile>,
}

#[derive(Debug, Serialize, Deserialize)]
struct MarkedFile {
    /// Relative to the entry directory.
    path: String,
    size: u64,
    executable: bool,
}

impl ToolCacheEntry {
    /// The entry for `key`.
    #[must_use]
    pub fn new(key: &ToolCacheKey<'_>) -> Self {
        let fingerprint = fingerprint(key);
        let dir = key
            .cache_root
            .join(key.source.provider_type())
            .join(key.name)
            .join(key.version)
            .join(&fingerprint[..DIRECTORY_FINGERPRINT_LENGTH]);
        Self { dir, fingerprint }
    }

    /// The directory the entry's files live in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The files a fetch recorded, when every one of them is still what it
    /// was recorded as. The first is the tool's primary file.
    #[must_use]
    pub fn cached_files(&self) -> Option<Vec<PathBuf>> {
        let marker = self.read_marker()?;
        if marker.files.is_empty() {
            return None;
        }
        marker
            .files
            .iter()
            .map(|file| self.verified(file))
            .collect()
    }

    /// Whether the entry can be used as it is.
    #[must_use]
    pub fn is_cached(&self) -> bool {
        self.cached_files().is_some()
    }

    /// The registry digest recorded when an OCI image was pulled, for an
    /// entry that can be used.
    #[must_use]
    pub fn cached_source_digest(&self) -> Option<String> {
        self.cached_files()?;
        self.read_marker()?.source_digest
    }

    /// Forget what a previous fetch produced, before files are changed: a
    /// fetch that stops half way must not leave a marker over half its work.
    ///
    /// # Errors
    ///
    /// Returns the error when the marker cannot be removed.
    pub fn invalidate(&self) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(MARKER)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Record `files` as what this fetch produced. Call it once the files
    /// are in place; the entry is not used before.
    ///
    /// # Errors
    ///
    /// Returns an error when a file is outside the entry, is not a regular
    /// file, is not executable where it has to be, or the marker cannot be
    /// written.
    pub fn commit(
        &self,
        files: &[ProducedFile<'_>],
        source_digest: Option<&str>,
    ) -> std::io::Result<()> {
        let mut marked = Vec::with_capacity(files.len());
        for file in files {
            let relative = file.path.strip_prefix(&self.dir).map_err(|_| {
                invalid(format!(
                    "{} is outside the cache entry {}",
                    file.path.display(),
                    self.dir.display()
                ))
            })?;
            let entry = MarkedFile {
                path: relative_string(relative).ok_or_else(|| {
                    invalid(format!(
                        "{} is not a plain relative path",
                        relative.display()
                    ))
                })?,
                size: 0,
                executable: file.executable,
            };
            let size = self.stat(&entry, file.path).ok_or_else(|| {
                invalid(format!(
                    "{} is not a regular file{}",
                    file.path.display(),
                    if file.executable {
                        " that can be executed"
                    } else {
                        ""
                    }
                ))
            })?;
            marked.push(MarkedFile { size, ..entry });
        }
        let record = Marker {
            layout: LAYOUT,
            fingerprint: self.fingerprint.clone(),
            source_digest: source_digest.map(str::to_string),
            files: marked,
        };
        let bytes = serde_json::to_vec(&record).map_err(std::io::Error::other)?;
        // Written whole or not at all, so a reader never sees a torn marker.
        let mut staged = create_staged(&self.dir)?;
        staged.write_all(&bytes)?;
        staged.sync_all()?;
        std::fs::rename(staged_path(&self.dir), self.dir.join(MARKER))
    }

    fn read_marker(&self) -> Option<Marker> {
        let bytes = std::fs::read(self.dir.join(MARKER)).ok()?;
        let marker: Marker = serde_json::from_slice(&bytes).ok()?;
        (marker.layout == LAYOUT && marker.fingerprint == self.fingerprint).then_some(marker)
    }

    fn verified(&self, file: &MarkedFile) -> Option<PathBuf> {
        let absolute = self.dir.join(&file.path);
        let size = self.stat(file, &absolute)?;
        (size == file.size).then_some(absolute)
    }

    /// The size of `absolute` when it is a regular file reached without a
    /// link, executable when `file` says so.
    fn stat(&self, file: &MarkedFile, absolute: &Path) -> Option<u64> {
        let relative = Path::new(&file.path);
        relative_string(relative)?;
        // No link anywhere between the entry and the file.
        let mut walked = self.dir.clone();
        let components: Vec<_> = relative.components().collect();
        for (index, component) in components.iter().enumerate() {
            walked.push(component);
            let metadata = std::fs::symlink_metadata(&walked).ok()?;
            if metadata.file_type().is_symlink() {
                return None;
            }
            let last = index + 1 == components.len();
            if last != metadata.file_type().is_file() {
                return None;
            }
            if last {
                debug_assert_eq!(walked, absolute);
                if file.executable && !is_executable(&metadata) {
                    return None;
                }
                return Some(metadata.len());
            }
        }
        None
    }
}

fn invalid(message: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message)
}

/// `path` as `/`-separated normal components, nothing else.
fn relative_string(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_string()),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    true
}

fn staged_path(dir: &Path) -> PathBuf {
    dir.join(format!("{MARKER}.staged"))
}

fn create_staged(dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    std::fs::File::create(staged_path(dir))
}

/// Hex digest of everything that decides which files an entry holds.
fn fingerprint(key: &ToolCacheKey<'_>) -> String {
    let identity = serde_json::json!({
        "layout": LAYOUT,
        "name": key.name,
        "version": key.version,
        "platform": key.platform,
        "source": key.source,
    });
    let mut hasher = Sha256::new();
    hasher.update(identity.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_manifest::tools::ToolExtract;

    fn github(asset: &str) -> ToolSource {
        ToolSource::GitHub {
            repo: "acme/tool".into(),
            tag: "v1".into(),
            asset: asset.into(),
            extract: vec![ToolExtract::Bin {
                path: "tool".into(),
                as_name: None,
            }],
        }
    }

    fn entry(root: &Path, platform: &str, source: &ToolSource) -> ToolCacheEntry {
        ToolCacheEntry::new(&ToolCacheKey {
            cache_root: root,
            name: "tool",
            version: "1.0.0",
            platform,
            source,
        })
    }

    fn produce(entry: &ToolCacheEntry, contents: &[u8]) -> PathBuf {
        let binary = entry.dir().join("bin").join("tool");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, contents).unwrap();
        make_executable(&binary);
        binary
    }

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(not(unix))]
    fn make_executable(_path: &Path) {}

    fn commit(entry: &ToolCacheEntry, binary: &Path) {
        entry
            .commit(
                &[ProducedFile {
                    path: binary,
                    executable: true,
                }],
                None,
            )
            .unwrap();
    }

    #[test]
    fn a_committed_entry_is_a_hit() {
        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let entry = entry(root.path(), "linux-x86_64", &source);
        assert!(!entry.is_cached(), "nothing was fetched yet");
        let binary = produce(&entry, b"binary");
        assert!(!entry.is_cached(), "files without a marker are not a hit");
        commit(&entry, &binary);
        assert_eq!(entry.cached_files(), Some(vec![binary]));
    }

    #[test]
    fn another_source_or_platform_never_reuses_the_files() {
        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let produced = entry(root.path(), "linux-x86_64", &source);
        let binary = produce(&produced, b"binary");
        commit(&produced, &binary);

        let other_asset = entry(root.path(), "linux-x86_64", &github("tool-other.tar.gz"));
        let other_platform = entry(root.path(), "linux-arm64", &source);
        assert_ne!(other_asset.dir(), produced.dir());
        assert_ne!(other_platform.dir(), produced.dir());
        assert!(!other_asset.is_cached());
        assert!(!other_platform.is_cached());
    }

    #[test]
    fn files_left_over_another_fingerprint_are_not_trusted() {
        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let produced = entry(root.path(), "linux-x86_64", &source);
        let binary = produce(&produced, b"binary");
        commit(&produced, &binary);
        // A marker written by something else into the same directory.
        let marker = std::fs::read_to_string(produced.dir().join(MARKER))
            .unwrap()
            .replace(&produced.fingerprint, &"0".repeat(64));
        std::fs::write(produced.dir().join(MARKER), marker).unwrap();
        assert!(!produced.is_cached());
    }

    #[test]
    fn a_changed_file_is_a_miss() {
        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let entry = entry(root.path(), "linux-x86_64", &source);
        let binary = produce(&entry, b"binary");
        commit(&entry, &binary);

        std::fs::write(&binary, b"truncated").unwrap();
        make_executable(&binary);
        assert!(!entry.is_cached(), "a file of another size is a miss");

        std::fs::remove_file(&binary).unwrap();
        std::fs::create_dir(&binary).unwrap();
        assert!(!entry.is_cached(), "a directory is not a binary");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_stripped_executable_bit_is_a_miss() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let entry = entry(root.path(), "linux-x86_64", &source);
        let binary = produce(&entry, b"binary");
        commit(&entry, &binary);

        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!entry.is_cached(), "a binary that cannot run is a miss");
        make_executable(&binary);
        assert!(entry.is_cached());

        let elsewhere = root.path().join("elsewhere");
        std::fs::write(&elsewhere, b"binary").unwrap();
        make_executable(&elsewhere);
        std::fs::remove_file(&binary).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &binary).unwrap();
        assert!(!entry.is_cached(), "a link out of the entry is a miss");

        std::fs::remove_file(&binary).unwrap();
        let moved = entry.dir().join("moved");
        std::fs::create_dir(&moved).unwrap();
        std::fs::write(moved.join("tool"), b"binary").unwrap();
        make_executable(&moved.join("tool"));
        std::fs::remove_dir(entry.dir().join("bin")).unwrap();
        std::os::unix::fs::symlink(&moved, entry.dir().join("bin")).unwrap();
        assert!(!entry.is_cached(), "a linked directory is a miss");
    }

    #[test]
    fn a_fetch_that_stops_half_way_leaves_no_hit() {
        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let entry = entry(root.path(), "linux-x86_64", &source);
        let binary = produce(&entry, b"binary");
        commit(&entry, &binary);
        assert!(entry.is_cached());

        entry.invalidate().unwrap();
        std::fs::write(&binary, b"half").unwrap();
        assert!(!entry.is_cached());
        entry.invalidate().unwrap();
    }

    #[test]
    fn a_commit_refuses_files_that_are_not_what_it_says() {
        let root = tempfile::tempdir().unwrap();
        let source = github("tool-linux.tar.gz");
        let entry = entry(root.path(), "linux-x86_64", &source);
        let outside = root.path().join("outside");
        std::fs::write(&outside, b"x").unwrap();
        let error = entry
            .commit(
                &[ProducedFile {
                    path: &outside,
                    executable: false,
                }],
                None,
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("outside the cache entry"),
            "{error}"
        );
        assert!(!entry.is_cached());
    }

    #[test]
    fn the_registry_digest_is_recorded_for_an_image() {
        let root = tempfile::tempdir().unwrap();
        let source = ToolSource::Oci {
            image: "ghcr.io/acme/tool:1".into(),
            path: "/usr/bin/tool".into(),
        };
        let entry = entry(root.path(), "linux-x86_64", &source);
        let binary = produce(&entry, b"binary");
        entry
            .commit(
                &[ProducedFile {
                    path: &binary,
                    executable: true,
                }],
                Some("sha256:abc"),
            )
            .unwrap();
        assert_eq!(entry.cached_source_digest().as_deref(), Some("sha256:abc"));
    }

    #[test]
    fn the_lockfile_round_trip_keeps_the_fingerprint() {
        let source = github("tool-linux.tar.gz");
        let locked = cuenv_manifest::lockfile::LockedToolPlatform {
            provider: "github".into(),
            digest: "sha256:x".into(),
            source: serde_json::to_value(&source).unwrap(),
            size: None,
            dependencies: Vec::new(),
        };
        let back = locked.to_tool_source().unwrap();
        let root = Path::new("/cache");
        assert_eq!(
            entry(root, "linux-x86_64", &source).dir(),
            entry(root, "linux-x86_64", &back).dir()
        );
    }
}
