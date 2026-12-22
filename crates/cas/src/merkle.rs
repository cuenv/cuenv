//! Merkle-tree construction over a directory.
//!
//! [`build_input_tree`] walks a directory, inserts every file into a [`Cas`]
//! and builds the corresponding [`Directory`] messages bottom-up. The root
//! digest identifies the entire input tree and is what an
//! [`Action`](crate::message::Action) references as its `input_root_digest`.

use crate::cas::{Cas, Staged};
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::links::{LinkPolicy, LinkSite};
use crate::message::{Directory, DirectoryNode, FileNode, SymlinkNode, Tree};
use crate::reapi::CanonicalMessage;
use crate::shared::SharedFile;
use async_recursion::async_recursion;
use bazel_remote_apis::build::bazel::remote::execution::v2::{
    Directory as PbDirectory, Tree as PbTree,
};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Build a Merkle tree from `root` and insert every node into `cas`.
///
/// Returns the digest of the root [`Directory`]. Symlinks and special files
/// are skipped for now; this is the input tree for hermetic task execution,
/// so only regular files and directories matter.
///
/// # Errors
///
/// Returns an error if any filesystem operation fails, if a child name is not
/// valid UTF-8, if a child blob cannot be stored in `cas`, or if a
/// [`Directory`] message cannot be serialized.
pub async fn build_input_tree(root: &Path, cas: &dyn Cas) -> Result<Digest> {
    let tree = build_directory(root, cas).await?;
    cas.put_bytes(&tree.to_canonical_bytes()?).await
}

/// Materialize a previously-built input tree to `destination`. The destination
/// directory is created if it does not exist.
///
/// Symbolic links in the tree are created as links, under
/// [`LinkPolicy::contained`]. See [`TreeStore`].
///
/// # Errors
///
/// Returns an error if any blob is missing from `cas`, if a [`Directory`]
/// message cannot be decoded, or if any filesystem operation fails.
pub async fn materialize_input_tree(
    cas: &dyn Cas,
    root_digest: &Digest,
    destination: &Path,
) -> Result<()> {
    TreeStore::new(cas, LinkPolicy::contained())
        .materialize_input(root_digest, destination)
        .await
        .map(|_| ())
}

/// Build a REAPI [`Tree`] for an output directory and store it in `cas`.
///
/// File contents are stored as ordinary CAS blobs. Descendant directories
/// are embedded in the `Tree` message as REAPI requires, preserving empty
/// directories without relying on separate `Directory` blobs. Symbolic links
/// are kept as links when they stay inside the tree ([`LinkPolicy::contained`]);
/// use [`TreeStore`] to let them reach further.
///
/// # Errors
///
/// Returns an error for filesystem failures, non-UTF-8 names, links the policy
/// refuses, special files, and CAS persistence failures.
pub async fn build_output_tree(root: &Path, cas: &dyn Cas) -> Result<Digest> {
    TreeStore::new(cas, LinkPolicy::contained())
        .build_output(root)
        .await
        .map(|built| built.tree_digest)
}

/// Materialize a REAPI output [`Tree`] at `destination`.
///
/// # Errors
///
/// Returns an error if the tree is malformed, references a missing child,
/// contains unsafe names or a link the policy refuses, if `destination` or an
/// entry already there is a symbolic link, or any file blob cannot be restored.
pub async fn materialize_output_tree(
    cas: &dyn Cas,
    tree_digest: &Digest,
    destination: &Path,
) -> Result<()> {
    TreeStore::new(cas, LinkPolicy::contained())
        .materialize_output(tree_digest, destination)
        .await
}

/// The two names a stored output directory has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltTree {
    /// Digest of the REAPI `Tree` blob that holds the whole directory.
    pub tree_digest: Digest,
    /// Digest of the root `Directory`, whose descendants are blobs of their
    /// own: the digest to use when the output becomes part of an input root.
    pub root_directory_digest: Digest,
}

/// A link a tree write created, for a caller that must check where it leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenLink {
    /// Where the link is, relative to the directory the tree was written to.
    pub path: PathBuf,
    /// The link's text, as stored.
    pub target: String,
}

/// A content-addressed store together with the links its trees may hold.
///
/// This is the one place a tree is written to disk. Cache restores, output
/// projection and input staging all go through it, so the rules below hold
/// for all of them:
///
/// - a symbolic link is created, never followed: if `destination`, or any
///   file or directory about to be created, already is a link, the write is
///   refused instead of landing wherever the link points;
/// - entry names are unique within a directory and must be single path
///   components, so no entry of a tree can be written through another;
/// - files and directories are written before links, and a link that already
///   exists is an error, never replaced;
/// - every link passes the [`LinkPolicy`], both when a tree is built and when
///   it is restored, because a restore may be reading an entry that another
///   machine wrote.
#[derive(Clone, Copy)]
pub struct TreeStore<'store> {
    cas: &'store dyn Cas,
    links: LinkPolicy,
}

impl<'store> TreeStore<'store> {
    /// A store whose trees may hold links allowed by `links`.
    #[must_use]
    pub fn new(cas: &'store dyn Cas, links: LinkPolicy) -> Self {
        Self { cas, links }
    }

    /// Build the output [`Tree`] of the directory at `root`.
    ///
    /// # Errors
    ///
    /// As for [`build_output_tree`].
    pub async fn build_output(&self, root: &Path) -> Result<BuiltTree> {
        let (root, children) = build_tree_directory(self, root, 0).await?;
        // The same directories are also stored one by one, so that another
        // action can name this output as a directory of its input root.
        for directory in &children {
            self.cas.put_bytes(&directory.to_canonical_bytes()?).await?;
        }
        let root_directory_digest = self.cas.put_bytes(&root.to_canonical_bytes()?).await?;
        let tree = Tree { root, children };
        let tree_digest = self.cas.put_bytes(&tree.to_canonical_bytes()?).await?;
        Ok(BuiltTree {
            tree_digest,
            root_directory_digest,
        })
    }

    /// Write the output [`Tree`] stored under `tree_digest` to `destination`.
    ///
    /// # Errors
    ///
    /// As for [`materialize_output_tree`].
    pub async fn materialize_output(&self, tree_digest: &Digest, destination: &Path) -> Result<()> {
        let tree = decode_tree(&self.cas.get(tree_digest).await?)?;
        let mut children = HashMap::with_capacity(tree.children.len());
        for child in tree.children {
            children.insert(directory_digest(&child)?, child);
        }
        let writer = TreeWriter {
            store: *self,
            sharing: Sharing::Never,
            shared: Mutex::new(Vec::new()),
            embedded: Some(&children),
            root: destination,
            written: Mutex::new(Vec::new()),
        };
        prepare_root(destination)?;
        write_directory(
            &writer,
            &tree.root,
            Place {
                path: destination,
                depth: 0,
            },
        )
        .await
    }

    /// Write the input tree whose root [`Directory`] is `root_digest`.
    ///
    /// # Errors
    ///
    /// As for [`materialize_input_tree`].
    pub async fn materialize_input(
        &self,
        root_digest: &Digest,
        destination: &Path,
    ) -> Result<Vec<WrittenLink>> {
        self.write_input(root_digest, destination, Sharing::Never)
            .await
            .map(|staged| staged.links)
    }

    /// Write the input tree whose root [`Directory`] is `root_digest`, for a
    /// task to read, with each file that needs no mode of its own a second
    /// name for its blob when the store can give one.
    ///
    /// The files that are not copies come back in the result. The caller
    /// checks them after the task has run with [`crate::sweep`].
    ///
    /// # Errors
    ///
    /// As for [`materialize_input_tree`].
    pub async fn stage_input(
        &self,
        root_digest: &Digest,
        destination: &Path,
    ) -> Result<StagedTree> {
        self.write_input(root_digest, destination, Sharing::Allowed)
            .await
    }

    async fn write_input(
        &self,
        root_digest: &Digest,
        destination: &Path,
        sharing: Sharing,
    ) -> Result<StagedTree> {
        let dir = decode_directory(&self.cas.get(root_digest).await?)?;
        let writer = TreeWriter {
            store: *self,
            sharing,
            shared: Mutex::new(Vec::new()),
            embedded: None,
            root: destination,
            written: Mutex::new(Vec::new()),
        };
        prepare_root(destination)?;
        write_directory(
            &writer,
            &dir,
            Place {
                path: destination,
                depth: 0,
            },
        )
        .await?;
        writer.into_staged()
    }
}

#[async_recursion]
async fn build_directory(dir: &Path, cas: &dyn Cas) -> Result<Directory> {
    // Collect children first so we can sort deterministically.
    let mut files: BTreeMap<String, (PathBuf, bool)> = BTreeMap::new();
    let mut subdirs: BTreeMap<String, PathBuf> = BTreeMap::new();

    let entries = fs::read_dir(dir).map_err(|e| Error::io(e, dir, "read_dir"))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(e, dir, "read_dir_entry"))?;
        let name = reapi_name(&entry)?;
        let path = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| Error::io(e, &path, "file_type"))?;
        if ft.is_dir() {
            subdirs.insert(name, path);
        } else if ft.is_file() {
            let is_executable = is_executable(&path)?;
            files.insert(name, (path, is_executable));
        }
        // Symlinks and other kinds are intentionally dropped.
    }

    let mut file_nodes: Vec<FileNode> = Vec::with_capacity(files.len());
    for (name, (path, is_executable)) in files {
        let digest = cas.put_file(&path).await?;
        file_nodes.push(FileNode {
            name,
            digest,
            is_executable,
        });
    }

    let mut dir_nodes: Vec<DirectoryNode> = Vec::with_capacity(subdirs.len());
    for (name, path) in subdirs {
        let child = build_directory(&path, cas).await?;
        let digest = cas.put_bytes(&child.to_canonical_bytes()?).await?;
        dir_nodes.push(DirectoryNode { name, digest });
    }

    Ok(Directory {
        files: file_nodes,
        directories: dir_nodes,
        symlinks: Vec::new(),
    })
}

#[async_recursion]
async fn build_tree_directory(
    store: &TreeStore<'_>,
    dir: &Path,
    depth: usize,
) -> Result<(Directory, Vec<Directory>)> {
    let mut files: BTreeMap<String, (PathBuf, bool)> = BTreeMap::new();
    let mut subdirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut links: BTreeMap<String, String> = BTreeMap::new();

    let entries = fs::read_dir(dir).map_err(|e| Error::io(e, dir, "read_dir"))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(e, dir, "read_dir_entry"))?;
        let name = reapi_name(&entry)?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| Error::io(e, &path, "file_type"))?;
        if file_type.is_dir() {
            subdirs.insert(name, path);
        } else if file_type.is_file() {
            files.insert(name, (path.clone(), is_executable(&path)?));
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path)
                .map_err(|e| Error::io(e, &path, "read_link"))?
                .into_os_string()
                .into_string()
                .map_err(|_| {
                    Error::configuration(format!(
                        "REAPI symlink targets must be valid UTF-8: {}",
                        path.display()
                    ))
                })?;
            store.links.check(LinkSite {
                depth,
                name: &name,
                target: &target,
            })?;
            links.insert(name, target);
        } else {
            return Err(Error::configuration(format!(
                "output tree contains an unsupported special file: {}",
                path.display()
            )));
        }
    }

    let mut file_nodes = Vec::with_capacity(files.len());
    for (name, (path, is_executable)) in files {
        file_nodes.push(FileNode {
            name,
            digest: store.cas.put_file(&path).await?,
            is_executable,
        });
    }

    let mut directory_nodes = Vec::with_capacity(subdirs.len());
    let mut children = Vec::new();
    for (name, path) in subdirs {
        let (child, descendants) = build_tree_directory(store, &path, depth + 1).await?;
        let digest = directory_digest(&child)?;
        directory_nodes.push(DirectoryNode { name, digest });
        children.push(child);
        children.extend(descendants);
    }

    Ok((
        Directory {
            files: file_nodes,
            directories: directory_nodes,
            symlinks: links
                .into_iter()
                .map(|(name, target)| SymlinkNode { name, target })
                .collect(),
        },
        children,
    ))
}

fn reapi_name(entry: &fs::DirEntry) -> Result<String> {
    let path = entry.path();
    entry.file_name().into_string().map_err(|_| {
        Error::configuration(format!(
            "REAPI path names must be valid UTF-8: {}",
            path.display()
        ))
    })
}

/// What a write needs: the store, and where child directories come from.
struct TreeWriter<'writer> {
    store: TreeStore<'writer>,
    /// Whether a file may be the store's own, under another name.
    sharing: Sharing,
    /// The files that are, so far.
    shared: Mutex<Vec<SharedFile>>,
    /// The directory the whole tree is written to.
    root: &'writer Path,
    /// Links created so far.
    written: Mutex<Vec<WrittenLink>>,
    /// The directories embedded in an output `Tree`, or `None` when each
    /// child is its own blob, as in an input tree.
    embedded: Option<&'writer HashMap<Digest, Directory>>,
}

/// Whether a tree's files may share the store's blobs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sharing {
    /// Every file is a copy of its own.
    Never,
    /// A file that needs no mode of its own may be a second name for its blob.
    Allowed,
}

/// A tree written for a task to read: its links, and the files that are the
/// store's own and must be checked afterwards.
#[derive(Debug, Default)]
pub struct StagedTree {
    /// The links the tree holds.
    pub links: Vec<WrittenLink>,
    /// The files staged as second names for blobs, below the tree's root.
    pub shared: Vec<SharedFile>,
}

impl TreeWriter<'_> {
    fn into_staged(self) -> Result<StagedTree> {
        let poisoned = || Error::configuration("tree writer state was poisoned".to_string());
        Ok(StagedTree {
            links: self.written.into_inner().map_err(|_| poisoned())?,
            shared: self.shared.into_inner().map_err(|_| poisoned())?,
        })
    }

    /// Write one file, as a second name for its blob when that is allowed.
    async fn write_file(&self, file: &FileNode, destination: &Path) -> Result<()> {
        if self.sharing == Sharing::Allowed && !file.is_executable {
            let staged = self.store.cas.stage_file(&file.digest, destination).await?;
            if staged == Staged::Linked {
                let path = destination
                    .strip_prefix(self.root)
                    .map_err(|_| {
                        Error::configuration(format!(
                            "file outside tree: {}",
                            destination.display()
                        ))
                    })?
                    .to_path_buf();
                let noted = SharedFile::note(path, destination, &file.digest)?;
                self.shared
                    .lock()
                    .map_err(|_| {
                        Error::configuration("tree writer state was poisoned".to_string())
                    })?
                    .push(noted);
            }
            return Ok(());
        }
        self.store.cas.get_to_file(&file.digest, destination).await
    }

    fn record_link(&self, at: &Path, target: &str) -> Result<()> {
        let path = at
            .strip_prefix(self.root)
            .map_err(|_| Error::configuration(format!("link outside tree: {}", at.display())))?
            .to_path_buf();
        self.written
            .lock()
            .map_err(|_| Error::configuration("tree writer state was poisoned".to_string()))?
            .push(WrittenLink {
                path,
                target: target.to_string(),
            });
        Ok(())
    }

    async fn child(&self, node: &DirectoryNode) -> Result<Directory> {
        match self.embedded {
            Some(children) => children.get(&node.digest).cloned().ok_or_else(|| {
                Error::serialization(format!(
                    "output Tree is missing child directory {} ({})",
                    node.name, node.digest
                ))
            }),
            None => decode_directory(&self.store.cas.get(&node.digest).await?),
        }
    }
}

/// Where a directory is written: its place on disk and how many directories
/// below the tree's root that is.
#[derive(Clone, Copy)]
struct Place<'place> {
    path: &'place Path,
    depth: usize,
}

#[async_recursion]
async fn write_directory(
    writer: &TreeWriter<'_>,
    directory: &Directory,
    place: Place<'async_recursion>,
) -> Result<()> {
    let Place {
        path: destination,
        depth,
    } = place;
    validate_entry_names(directory)?;
    for file in &directory.files {
        let destination = destination.join(safe_node_name(&file.name)?);
        refuse_link_at(&destination)?;
        writer.write_file(file, &destination).await?;
        #[cfg(unix)]
        if file.is_executable {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&destination)
                .map_err(|e| Error::io(e, &destination, "metadata"))?
                .permissions();
            permissions.set_mode(permissions.mode() | 0o111);
            fs::set_permissions(&destination, permissions)
                .map_err(|e| Error::io(e, &destination, "set_permissions"))?;
        }
    }
    for node in &directory.directories {
        let child = writer.child(node).await?;
        let destination = destination.join(safe_node_name(&node.name)?);
        make_directory(&destination)?;
        write_directory(
            writer,
            &child,
            Place {
                path: &destination,
                depth: depth + 1,
            },
        )
        .await?;
    }
    for link in &directory.symlinks {
        let name = safe_node_name(&link.name)?;
        writer.store.links.check(LinkSite {
            depth,
            name,
            target: &link.target,
        })?;
        let at = destination.join(name);
        create_link(&link.target, &at)?;
        writer.record_link(&at, &link.target)?;
    }
    Ok(())
}

/// Make `destination` ready to be written into: a directory that is not a link.
fn prepare_root(destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io(e, parent, "create_dir_all"))?;
    }
    make_directory(destination)
}

/// Create `path` as a directory, or accept it if it already is one.
/// A link in its place is refused, even one that points at a directory.
fn make_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(metadata) if metadata.file_type().is_symlink() => Err(through_link(path)),
        Ok(_) => Err(Error::configuration(format!(
            "cannot restore a directory over a file: {}",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|e| Error::io(e, path, "create_dir"))
        }
        Err(e) => Err(Error::io(e, path, "symlink_metadata")),
    }
}

/// Refuse to write a file where a link already sits: the write would follow it.
fn refuse_link_at(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(through_link(path)),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(e, path, "symlink_metadata")),
    }
}

fn through_link(path: &Path) -> Error {
    Error::configuration(format!(
        "refusing to write through a symbolic link: {}",
        path.display()
    ))
}

#[cfg(unix)]
fn create_link(target: &str, path: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, path).map_err(|e| Error::io(e, path, "symlink"))
}

#[cfg(not(unix))]
fn create_link(_target: &str, path: &Path) -> Result<()> {
    Err(Error::configuration(format!(
        "cannot restore a symbolic link on this platform: {}",
        path.display()
    )))
}

/// Reject a [`Directory`] that names the same entry twice.
///
/// REAPI requires every name in a directory to be unique across files,
/// subdirectories and symlinks. A tree that breaks the rule would otherwise
/// be materialized entry by entry, and a later entry would silently
/// overwrite an earlier one — so a malformed or hostile cache entry must be
/// refused, not partly restored.
///
/// # Errors
///
/// Returns an error naming the first repeated entry.
pub(crate) fn validate_entry_names(directory: &Directory) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let names = directory
        .files
        .iter()
        .map(|file| file.name.as_str())
        .chain(directory.directories.iter().map(|dir| dir.name.as_str()))
        .chain(directory.symlinks.iter().map(|link| link.name.as_str()));
    for name in names {
        if !seen.insert(name) {
            return Err(Error::serialization(format!(
                "output Tree directory names {name:?} more than once"
            )));
        }
    }
    Ok(())
}

fn safe_node_name(name: &str) -> Result<&str> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(name),
        _ => Err(Error::serialization(format!(
            "unsafe output Tree node name: {name:?}"
        ))),
    }
}

/// Decode a `Directory` blob from its REAPI protobuf encoding.
///
/// # Errors
///
/// Returns an error if the bytes are not a valid `Directory` message or a
/// child digest is missing.
pub fn decode_directory(bytes: &[u8]) -> Result<Directory> {
    let proto = <PbDirectory as prost::Message>::decode(bytes)
        .map_err(|e| Error::serialization(format!("decode Directory: {e}")))?;
    Directory::from_proto(&proto)
}

/// Decode a `Tree` blob from its REAPI protobuf encoding.
///
/// # Errors
///
/// Returns an error if the bytes are not a valid `Tree`, the root is absent,
/// or a child digest is malformed.
pub fn decode_tree(bytes: &[u8]) -> Result<Tree> {
    let proto = <PbTree as prost::Message>::decode(bytes)
        .map_err(|e| Error::serialization(format!("decode Tree: {e}")))?;
    Tree::from_proto(&proto)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path).map_err(|e| Error::io(e, path, "metadata"))?;
    Ok(meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> Result<bool> {
    Ok(false)
}

/// Convenience: compute the digest of a [`Directory`] without inserting it.
///
/// Useful for tests and for callers that want to compare digests before
/// committing anything to the CAS.
///
/// # Errors
///
/// Returns an error if the [`Directory`] cannot be canonically encoded.
pub fn directory_digest(dir: &Directory) -> Result<Digest> {
    crate::digest::digest_of(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cas::LocalCas;
    use tempfile::TempDir;

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    #[tokio::test]
    async fn build_flat_directory() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        write(&src.join("a.txt"), b"A");
        write(&src.join("b.txt"), b"B");

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let root_digest = build_input_tree(&src, &cas).await.unwrap();

        // Materialize into a fresh directory and assert content matches.
        let out = TempDir::new().unwrap();
        materialize_input_tree(&cas, &root_digest, out.path())
            .await
            .unwrap();
        assert_eq!(fs::read(out.path().join("a.txt")).unwrap(), b"A");
        assert_eq!(fs::read(out.path().join("b.txt")).unwrap(), b"B");
    }

    #[tokio::test]
    async fn build_nested_directory() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        write(&src.join("top.txt"), b"top");
        write(&src.join("sub/one.txt"), b"one");
        write(&src.join("sub/nested/two.txt"), b"two");

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let root_digest = build_input_tree(&src, &cas).await.unwrap();

        let out = TempDir::new().unwrap();
        materialize_input_tree(&cas, &root_digest, out.path())
            .await
            .unwrap();
        assert_eq!(fs::read(out.path().join("top.txt")).unwrap(), b"top");
        assert_eq!(fs::read(out.path().join("sub/one.txt")).unwrap(), b"one");
        assert_eq!(
            fs::read(out.path().join("sub/nested/two.txt")).unwrap(),
            b"two"
        );
    }

    #[tokio::test]
    async fn same_content_yields_same_root_digest() {
        let mk = || {
            let tmp = TempDir::new().unwrap();
            let src = tmp.path().join("src");
            write(&src.join("a.txt"), b"A");
            write(&src.join("sub/b.txt"), b"B");
            (tmp, src)
        };
        let (_tmp1, src1) = mk();
        let (_tmp2, src2) = mk();

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let d1 = build_input_tree(&src1, &cas).await.unwrap();
        let d2 = build_input_tree(&src2, &cas).await.unwrap();
        assert_eq!(d1, d2, "identical trees must hash the same");
    }

    #[tokio::test]
    async fn differing_content_yields_different_root_digest() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        write(&a.join("x.txt"), b"one");
        write(&b.join("x.txt"), b"two");

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let da = build_input_tree(&a, &cas).await.unwrap();
        let db = build_input_tree(&b, &cas).await.unwrap();
        assert_ne!(da, db);
    }

    // APFS refuses to create a name that is not valid UTF-8, so the setup
    // itself fails on macOS; the check under test is exercised on Linux.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn input_tree_rejects_non_utf8_names() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        write(&src.join(OsStr::from_bytes(b"invalid-\xff")), b"content");

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let error = build_input_tree(&src, &cas).await.unwrap_err();

        assert!(error.to_string().contains("must be valid UTF-8"));
    }

    // APFS refuses to create a name that is not valid UTF-8, so the setup
    // itself fails on macOS; the check under test is exercised on Linux.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn output_tree_rejects_non_utf8_names() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src");
        write(&src.join(OsStr::from_bytes(b"invalid-\xff")), b"content");

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let error = build_output_tree(&src, &cas).await.unwrap_err();

        assert!(error.to_string().contains("must be valid UTF-8"));
    }

    // ---- symbolic links -------------------------------------------------

    #[cfg(unix)]
    fn link(target: &str, at: &Path) {
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        std::os::unix::fs::symlink(target, at).unwrap();
    }

    #[cfg(unix)]
    async fn stored_tree(root: Directory, children: Vec<Directory>, cas: &LocalCas) -> Digest {
        let tree = Tree { root, children };
        cas.put_bytes(&tree.to_canonical_bytes().unwrap())
            .await
            .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_output_tree_keeps_its_links_and_restores_them_as_links() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("node_modules");
        write(&src.join(".store/pkg@1/node_modules/pkg/index.js"), b"js");
        write(&src.join(".store/dep@1/node_modules/dep/index.js"), b"dep");
        link(
            "../../dep@1/node_modules/dep",
            &src.join(".store/pkg@1/node_modules/dep"),
        );
        link(".store/pkg@1/node_modules/pkg", &src.join("pkg"));

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let digest = build_output_tree(&src, &cas).await.unwrap();

        let out = TempDir::new().unwrap();
        let restored = out.path().join("node_modules");
        materialize_output_tree(&cas, &digest, &restored)
            .await
            .unwrap();

        assert_eq!(
            fs::read_link(restored.join("pkg")).unwrap(),
            Path::new(".store/pkg@1/node_modules/pkg")
        );
        assert_eq!(fs::read(restored.join("pkg/index.js")).unwrap(), b"js");
        assert_eq!(
            fs::read(restored.join(".store/pkg@1/node_modules/dep/index.js")).unwrap(),
            b"dep",
            "a link between store entries resolves after restore"
        );
        // The same tree built again has the same digest.
        assert_eq!(build_output_tree(&src, &cas).await.unwrap(), digest);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_may_leave_the_tree_only_as_far_as_the_policy_allows() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("packages/p/node_modules");
        write(&tmp.path().join("packages/lib/index.js"), b"lib");
        link("../../lib", &src.join("lib"));

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();

        let refused = build_output_tree(&src, &cas).await.unwrap_err();
        assert!(refused.to_string().contains("climbs out"), "{refused}");
        let one = TreeStore::new(&cas, LinkPolicy::within_ancestors(1));
        assert!(one.build_output(&src).await.is_err());

        let two = TreeStore::new(&cas, LinkPolicy::within_ancestors(2));
        let digest = two.build_output(&src).await.unwrap().tree_digest;
        // The same tree is refused on restore by a store that allows less.
        let out = TempDir::new().unwrap();
        let error = materialize_output_tree(&cas, &digest, &out.path().join("nm"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("climbs out"), "{error}");
        two.materialize_output(&digest, &out.path().join("nm2"))
            .await
            .unwrap();
        assert_eq!(
            fs::read_link(out.path().join("nm2/lib")).unwrap(),
            Path::new("../../lib")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_absolute_link_is_refused_when_building() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("out");
        write(&src.join("a"), b"a");
        link("/etc/passwd", &src.join("passwd"));

        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let store = TreeStore::new(&cas, LinkPolicy::within_ancestors(64));
        let error = store.build_output(&src).await.unwrap_err();
        assert!(error.to_string().contains("absolute"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hostile_tree_with_an_absolute_or_escaping_link_is_not_restored() {
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        for target in ["/etc/passwd", "../../../../etc/passwd", ""] {
            let root = Directory {
                symlinks: vec![SymlinkNode {
                    name: "evil".into(),
                    target: target.into(),
                }],
                ..Directory::default()
            };
            let digest = stored_tree(root, vec![], &cas).await;
            let out = TempDir::new().unwrap();
            let destination = out.path().join("dst");
            let error = materialize_output_tree(&cas, &digest, &destination)
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("refusing symbolic link"),
                "{target}: {error}"
            );
            assert!(
                fs::symlink_metadata(destination.join("evil")).is_err(),
                "no link was created for {target:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_name_cannot_be_both_a_link_and_something_written_through_it() {
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let file = cas.put_bytes(b"payload").await.unwrap();
        let child = Directory {
            files: vec![FileNode {
                name: "authorized_keys".into(),
                digest: file,
                is_executable: false,
            }],
            ..Directory::default()
        };
        let child_digest = directory_digest(&child).unwrap();
        // `evil` is a link to a directory and also a directory holding a file:
        // restoring both would write the file through the link.
        let root = Directory {
            directories: vec![DirectoryNode {
                name: "evil".into(),
                digest: child_digest,
            }],
            symlinks: vec![SymlinkNode {
                name: "evil".into(),
                target: "..".into(),
            }],
            ..Directory::default()
        };
        let digest = stored_tree(root, vec![child], &cas).await;

        let out = TempDir::new().unwrap();
        let error = materialize_output_tree(&cas, &digest, &out.path().join("dst"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("more than once"), "{error}");
        assert!(!out.path().join("authorized_keys").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_restore_never_writes_through_a_link_already_on_disk() {
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let src = TempDir::new().unwrap();
        write(&src.path().join("file.txt"), b"new");
        write(&src.path().join("sub/inner.txt"), b"new");
        let digest = build_output_tree(src.path(), &cas).await.unwrap();

        // A file name that is a link to a file the restore must not touch.
        let out = TempDir::new().unwrap();
        let victim = out.path().join("victim.txt");
        fs::write(&victim, b"precious").unwrap();
        let dst = out.path().join("dst");
        fs::create_dir(&dst).unwrap();
        link("../victim.txt", &dst.join("file.txt"));
        let error = materialize_output_tree(&cas, &digest, &dst)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("through a symbolic link"),
            "{error}"
        );
        assert_eq!(fs::read(&victim).unwrap(), b"precious");

        // A directory name that is a link to a directory outside.
        let outside = out.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let dst2 = out.path().join("dst2");
        fs::create_dir(&dst2).unwrap();
        link("../outside", &dst2.join("sub"));
        assert!(materialize_output_tree(&cas, &digest, &dst2).await.is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none());

        // The destination itself being a link.
        let real = out.path().join("real");
        fs::create_dir(&real).unwrap();
        let alias = out.path().join("alias");
        link("real", &alias);
        assert!(
            materialize_output_tree(&cas, &digest, &alias)
                .await
                .is_err()
        );
        assert!(fs::read_dir(&real).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_that_already_exists_is_an_error_not_a_replacement() {
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let src = TempDir::new().unwrap();
        write(&src.path().join("a"), b"a");
        link("a", &src.path().join("l"));
        let digest = build_output_tree(src.path(), &cas).await.unwrap();

        let out = TempDir::new().unwrap();
        let dst = out.path().join("dst");
        fs::create_dir(&dst).unwrap();
        link("elsewhere", &dst.join("l"));
        assert!(materialize_output_tree(&cas, &digest, &dst).await.is_err());
        assert_eq!(
            fs::read_link(dst.join("l")).unwrap(),
            Path::new("elsewhere")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_input_tree_restores_its_links() {
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();
        let blob = cas.put_bytes(b"x").await.unwrap();
        let leaf = Directory {
            files: vec![FileNode {
                name: "f".into(),
                digest: blob,
                is_executable: false,
            }],
            ..Directory::default()
        };
        let leaf_digest = cas
            .put_bytes(&leaf.to_canonical_bytes().unwrap())
            .await
            .unwrap();
        let root = Directory {
            directories: vec![DirectoryNode {
                name: "d".into(),
                digest: leaf_digest,
            }],
            symlinks: vec![SymlinkNode {
                name: "l".into(),
                target: "d/f".into(),
            }],
            ..Directory::default()
        };
        let root_digest = cas
            .put_bytes(&root.to_canonical_bytes().unwrap())
            .await
            .unwrap();

        let out = TempDir::new().unwrap();
        materialize_input_tree(&cas, &root_digest, out.path())
            .await
            .unwrap();
        assert_eq!(fs::read(out.path().join("l")).unwrap(), b"x");
        assert_eq!(
            fs::read_link(out.path().join("l")).unwrap(),
            Path::new("d/f")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_staged_tree_shares_files_that_need_no_mode_and_copies_the_rest() {
        use std::os::unix::fs::MetadataExt;
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap().without_reflinks();
        let plain = cas.put_bytes(b"plain").await.unwrap();
        let tool = cas.put_bytes(b"#!/bin/sh").await.unwrap();
        let root = Directory {
            files: vec![
                FileNode {
                    name: "plain".into(),
                    digest: plain.clone(),
                    is_executable: false,
                },
                FileNode {
                    name: "tool".into(),
                    digest: tool.clone(),
                    is_executable: true,
                },
            ],
            symlinks: vec![SymlinkNode {
                name: "l".into(),
                target: "plain".into(),
            }],
            ..Directory::default()
        };
        let root_digest = cas
            .put_bytes(&root.to_canonical_bytes().unwrap())
            .await
            .unwrap();

        let out = TempDir::new().unwrap();
        let staged = TreeStore::new(&cas, LinkPolicy::contained())
            .stage_input(&root_digest, out.path())
            .await
            .unwrap();

        assert_eq!(staged.links.len(), 1);
        let shared: Vec<_> = staged.shared.iter().map(|f| f.path.clone()).collect();
        assert_eq!(shared, [PathBuf::from("plain")]);
        let blob = |digest: &Digest| fs::metadata(cas.blob_path(digest).unwrap()).unwrap();
        assert_eq!(
            fs::metadata(out.path().join("plain")).unwrap().ino(),
            blob(&plain).ino(),
            "a file that needs no mode is the blob itself"
        );
        assert_ne!(
            fs::metadata(out.path().join("tool")).unwrap().ino(),
            blob(&tool).ino(),
            "an executable has a mode of its own, so it is a copy"
        );
        assert_ne!(
            fs::metadata(out.path().join("tool")).unwrap().mode() & 0o111,
            0
        );
        assert_eq!(
            blob(&tool).mode() & 0o111,
            0,
            "the blob of an executable is not made executable"
        );
        assert_eq!(
            crate::sweep(&cas, out.path(), &staged.shared)
                .await
                .unwrap(),
            Vec::<PathBuf>::new()
        );
    }

    #[tokio::test]
    async fn an_output_is_also_stored_as_a_hierarchy_that_restores_as_an_input_tree() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("out");
        write(&src.join("top.txt"), b"top");
        write(&src.join("sub/nested/leaf.txt"), b"leaf");
        let cas_root = TempDir::new().unwrap();
        let cas = LocalCas::open(cas_root.path()).unwrap();

        let built = TreeStore::new(&cas, LinkPolicy::contained())
            .build_output(&src)
            .await
            .unwrap();
        let tree = decode_tree(&cas.get(&built.tree_digest).await.unwrap()).unwrap();
        assert_eq!(
            directory_digest(&tree.root).unwrap(),
            built.root_directory_digest
        );

        let out = TempDir::new().unwrap();
        materialize_input_tree(&cas, &built.root_directory_digest, out.path())
            .await
            .unwrap();
        assert_eq!(
            fs::read(out.path().join("sub/nested/leaf.txt")).unwrap(),
            b"leaf"
        );
        assert_eq!(fs::read(out.path().join("top.txt")).unwrap(), b"top");
    }
}
