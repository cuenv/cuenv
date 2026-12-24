//! Referential integrity checks for [`ActionResult`] records.
//!
//! An [`ActionCache`](crate::action_cache::ActionCache) entry is only a
//! promise: it names blobs by digest, and nothing stops those blobs from
//! being evicted, garbage-collected or never uploaded in the first place.
//! Serving such an entry as a cache hit fails partway through
//! materialization and leaves the caller with a half-restored output tree.
//!
//! [`missing_blobs`] lets a caller check the promise before acting on it,
//! so a dangling entry degrades to an ordinary cache miss.

use crate::cas::Cas;
use crate::digest::Digest;
use crate::error::{Error, Result};
use crate::message::{ActionResult, Directory};
use async_recursion::async_recursion;
use std::collections::{HashMap, HashSet};

/// Maximum directory nesting walked while checking an output tree.
///
/// Content addressing makes genuine cycles impossible — a child's digest is
/// derived from its content, so a directory cannot contain itself — but a
/// corrupt or hostile store is not bound by that, and an unbounded walk
/// would hang rather than report the corruption.
const MAX_TREE_DEPTH: usize = 128;

/// Digests referenced by `result` that `cas` does not currently hold.
///
/// An empty vector means every blob the result names is present and the
/// result can be materialized without a mid-way failure. Output directory
/// trees are walked transitively, so a missing leaf deep inside a cached
/// tree is reported rather than discovered during materialization.
///
/// Digests are returned in discovery order with duplicates removed.
///
/// # Errors
///
/// Returns an error if the store cannot be queried, if a directory message
/// cannot be decoded, or if an output tree nests deeper than
/// [`MAX_TREE_DEPTH`].
pub async fn missing_blobs(cas: &dyn Cas, result: &ActionResult) -> Result<Vec<Digest>> {
    let mut inventory = BlobInventory::default();

    let direct: Vec<&Digest> = result
        .output_files
        .iter()
        .map(|file| &file.digest)
        .chain(result.stdout_digest.iter())
        .chain(result.stderr_digest.iter())
        .collect();
    for digest in direct {
        check(cas, digest, &mut inventory).await?;
    }

    for directory in &result.output_directories {
        if !check(cas, &directory.tree_digest, &mut inventory).await? {
            // Root is absent: nothing to walk, and the caller already knows
            // the tree cannot be materialized.
            continue;
        }
        let tree =
            crate::merkle::decode_tree(&cas.get(&directory.tree_digest).await?).map_err(|e| {
                Error::serialization(format!("decode Tree {}: {e}", directory.tree_digest))
            })?;
        let mut children = HashMap::with_capacity(tree.children.len());
        for child in tree.children {
            children.insert(crate::merkle::directory_digest(&child)?, child);
        }
        let mut walk = TreeWalk {
            cas,
            children: &children,
            inventory: &mut inventory,
        };
        walk_tree(&mut walk, &tree.root, 0).await?;
        if let Some(root) = &directory.root_directory_digest {
            check_hierarchy(cas, root, &mut inventory).await?;
        }
    }

    Ok(inventory.missing)
}

/// The output directories of `result` whose `Tree` and advertised root
/// `Directory` digest do not describe the same directory.
///
/// An action result names an output directory twice: by the `Tree` that
/// restoring it reads, and by the root digest that staging it for a consumer
/// reads. Each can be a valid object while the pair disagrees, and then the
/// workspace and the consumers would see different contents. A result without
/// a root digest has nothing to compare and is not reported.
///
/// This reads one `Tree` blob per output directory that has a root digest, so
/// it is meant for a result that comes from outside this machine.
///
/// # Errors
///
/// Returns an error if a `Tree` blob cannot be read or decoded.
pub async fn inconsistent_roots(cas: &dyn Cas, result: &ActionResult) -> Result<Vec<String>> {
    let mut inconsistent = Vec::new();
    for directory in &result.output_directories {
        let Some(advertised) = &directory.root_directory_digest else {
            continue;
        };
        let tree =
            crate::merkle::decode_tree(&cas.get(&directory.tree_digest).await?).map_err(|e| {
                Error::serialization(format!("decode Tree {}: {e}", directory.tree_digest))
            })?;
        if &crate::merkle::directory_digest(&tree.root)? != advertised {
            inconsistent.push(directory.path.clone());
        }
    }
    Ok(inconsistent)
}

/// Digests referenced directly by `result` that `cas` does not hold, without
/// walking into output directories.
///
/// For an output directory only the blobs that name it are checked: its
/// `Tree` and the root of its `Directory` hierarchy. Whether every file under
/// it is present is left to whoever restores or stages it, which finds out as
/// it fetches them. This is the check for a caller that may not need the
/// directory's files at all, because it already has them on disk: walking a
/// tree of a hundred thousand files costs a store lookup per file.
///
/// # Errors
///
/// Returns an error if the store cannot be queried.
pub async fn missing_top_level_blobs(cas: &dyn Cas, result: &ActionResult) -> Result<Vec<Digest>> {
    let mut inventory = BlobInventory::default();
    let mut direct: Vec<&Digest> = result
        .output_files
        .iter()
        .map(|file| &file.digest)
        .chain(result.stdout_digest.iter())
        .chain(result.stderr_digest.iter())
        .collect();
    for directory in &result.output_directories {
        direct.push(&directory.tree_digest);
        direct.extend(directory.root_directory_digest.iter());
    }
    for digest in direct {
        check(cas, digest, &mut inventory).await?;
    }
    Ok(inventory.missing)
}

/// All CAS blob digests transitively referenced by `result`.
///
/// Includes `output_files`, `stdout_digest`, `stderr_digest`, each
/// `output_directories[i].tree_digest`, and every leaf file digest inside each
/// decoded `Tree`. Digests are returned in discovery order with duplicates
/// removed.
///
/// # Errors
///
/// Returns an error if a referenced `Tree` blob cannot be read or decoded, if
/// a directory entry name is invalid, or if an output tree nests deeper than
/// [`MAX_TREE_DEPTH`].
pub async fn referenced_blobs(cas: &dyn Cas, result: &ActionResult) -> Result<Vec<Digest>> {
    let mut digests = OrderedDigests::default();

    for file in &result.output_files {
        digests.insert(&file.digest);
    }
    if let Some(stdout) = &result.stdout_digest {
        digests.insert(stdout);
    }
    if let Some(stderr) = &result.stderr_digest {
        digests.insert(stderr);
    }

    for directory in &result.output_directories {
        digests.insert(&directory.tree_digest);
        let tree =
            crate::merkle::decode_tree(&cas.get(&directory.tree_digest).await?).map_err(|e| {
                Error::serialization(format!("decode Tree {}: {e}", directory.tree_digest))
            })?;
        let mut children = HashMap::with_capacity(tree.children.len());
        for child in tree.children {
            children.insert(crate::merkle::directory_digest(&child)?, child);
        }
        digests.collect_tree_digests(&children, &tree.root, 0)?;
        if let Some(root) = &directory.root_directory_digest {
            collect_hierarchy(cas, root, &mut digests).await?;
        }
    }

    Ok(digests.ordered)
}

/// The blobs that explain an action: the [`Action`](crate::message::Action)
/// message itself, its [`Command`](crate::message::Command), and every
/// directory message of its input tree.
///
/// None of them is named by an [`ActionResult`], so a sweep that keeps only
/// what results name would remove them while the entry they explain is still
/// served, and `cuenv cache inspect` and `diff` would stop working on it.
/// Whatever is missing or does not decode is left out: it explains nothing,
/// and a store with no such records is an ordinary one. Input file contents
/// are not part of the record.
pub async fn action_record_blobs(cas: &dyn Cas, action: &Digest) -> Vec<Digest> {
    use bazel_remote_apis::build::bazel::remote::execution::v2 as pb;
    use prost::Message as _;

    let mut found = vec![action.clone()];
    let Ok(bytes) = cas.get(action).await else {
        return Vec::new();
    };
    let Ok(proto) = pb::Action::decode(bytes.as_slice()) else {
        return Vec::new();
    };
    let Ok(message) = crate::message::Action::from_proto(&proto) else {
        return Vec::new();
    };
    found.push(message.command_digest);

    let mut seen = HashSet::new();
    let mut pending = vec![message.input_root_digest];
    while let Some(digest) = pending.pop() {
        if !seen.insert(digest.clone()) || seen.len() > MAX_RECORD_DIRECTORIES {
            continue;
        }
        let Ok(bytes) = cas.get(&digest).await else {
            continue;
        };
        let Ok(proto) = pb::Directory::decode(bytes.as_slice()) else {
            continue;
        };
        let Ok(directory) = Directory::from_proto(&proto) else {
            continue;
        };
        found.push(digest);
        pending.extend(directory.directories.into_iter().map(|node| node.digest));
    }
    found
}

/// The most input directories kept for one action. A store that names more is
/// corrupt or hostile, and an unbounded walk would hang a sweep.
const MAX_RECORD_DIRECTORIES: usize = 100_000;

#[derive(Default)]
struct OrderedDigests {
    seen: HashSet<Digest>,
    ordered: Vec<Digest>,
}

impl OrderedDigests {
    fn insert(&mut self, digest: &Digest) {
        if self.seen.insert(digest.clone()) {
            self.ordered.push(digest.clone());
        }
    }

    fn collect_tree_digests(
        &mut self,
        children: &HashMap<Digest, Directory>,
        directory: &Directory,
        depth: usize,
    ) -> Result<()> {
        if depth >= MAX_TREE_DEPTH {
            return Err(Error::serialization(format!(
                "output tree nests deeper than {MAX_TREE_DEPTH} levels"
            )));
        }
        crate::merkle::validate_entry_names(directory)?;

        for file in &directory.files {
            self.insert(&file.digest);
        }
        for child in &directory.directories {
            let child_directory = children.get(&child.digest).ok_or_else(|| {
                Error::serialization(format!(
                    "output Tree is missing child directory {} ({})",
                    child.name, child.digest
                ))
            })?;
            self.collect_tree_digests(children, child_directory, depth + 1)?;
        }
        Ok(())
    }
}

/// Check that every `Directory` blob of a hierarchy is present.
///
/// File blobs are not looked at again: the output's `Tree` already names the
/// same files. A hierarchy is only worth anything whole, so a missing
/// directory blob makes the entry dangling like any other missing blob.
async fn check_hierarchy(
    cas: &dyn Cas,
    root: &Digest,
    inventory: &mut BlobInventory,
) -> Result<()> {
    let mut pending = vec![(root.clone(), 0_usize)];
    while let Some((digest, depth)) = pending.pop() {
        if depth >= MAX_TREE_DEPTH {
            return Err(Error::serialization(format!(
                "output tree nests deeper than {MAX_TREE_DEPTH} levels"
            )));
        }
        if !check(cas, &digest, inventory).await? {
            continue;
        }
        let directory = crate::merkle::decode_directory(&cas.get(&digest).await?)?;
        pending.extend(
            directory
                .directories
                .into_iter()
                .map(|child| (child.digest, depth + 1)),
        );
    }
    Ok(())
}

/// Add the `Directory` blobs of a hierarchy to `digests`.
async fn collect_hierarchy(
    cas: &dyn Cas,
    root: &Digest,
    digests: &mut OrderedDigests,
) -> Result<()> {
    let mut pending = vec![(root.clone(), 0_usize)];
    while let Some((digest, depth)) = pending.pop() {
        if depth >= MAX_TREE_DEPTH {
            return Err(Error::serialization(format!(
                "output tree nests deeper than {MAX_TREE_DEPTH} levels"
            )));
        }
        digests.insert(&digest);
        let directory = crate::merkle::decode_directory(&cas.get(&digest).await?)?;
        pending.extend(
            directory
                .directories
                .into_iter()
                .map(|child| (child.digest, depth + 1)),
        );
    }
    Ok(())
}

#[derive(Default)]
struct BlobInventory {
    seen: HashSet<Digest>,
    missing: Vec<Digest>,
}

/// Record `digest` as missing if the store does not hold it.
///
/// Returns whether the blob is present. Digests already visited are skipped
/// and reported using their first-seen presence.
async fn check(cas: &dyn Cas, digest: &Digest, inventory: &mut BlobInventory) -> Result<bool> {
    if !inventory.seen.insert(digest.clone()) {
        return Ok(!inventory.missing.contains(digest));
    }
    if cas.contains(digest).await? {
        return Ok(true);
    }
    inventory.missing.push(digest.clone());
    Ok(false)
}

struct TreeWalk<'tree_walk> {
    cas: &'tree_walk dyn Cas,
    children: &'tree_walk HashMap<Digest, Directory>,
    inventory: &'tree_walk mut BlobInventory,
}

#[async_recursion]
async fn walk_tree(walk: &mut TreeWalk<'_>, directory: &Directory, depth: usize) -> Result<()> {
    if depth >= MAX_TREE_DEPTH {
        return Err(Error::serialization(format!(
            "output tree nests deeper than {MAX_TREE_DEPTH} levels"
        )));
    }
    // A tree that cannot be materialized faithfully is as unusable as one
    // with a missing blob, and must be rejected before anything is written.
    crate::merkle::validate_entry_names(directory)?;

    for file in &directory.files {
        check(walk.cas, &file.digest, walk.inventory).await?;
    }
    let children = walk.children;
    for child in &directory.directories {
        let child_directory = children.get(&child.digest).ok_or_else(|| {
            Error::serialization(format!(
                "output Tree is missing child directory {} ({})",
                child.name, child.digest
            ))
        })?;
        walk_tree(walk, child_directory, depth + 1).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cas::LocalCas;
    use crate::message::{
        Directory, DirectoryNode, ExecutionMetadata, FileNode, OutputDirectory, OutputFile, Tree,
    };
    use crate::reapi::CanonicalMessage;
    use tempfile::TempDir;

    fn result_with_output(digest: Digest) -> ActionResult {
        ActionResult {
            output_files: vec![OutputFile {
                path: "out.txt".into(),
                digest,
                is_executable: false,
            }],
            output_directories: vec![],
            exit_code: 0,
            stdout_digest: None,
            stderr_digest: None,
            execution_metadata: ExecutionMetadata::default(),
        }
    }

    #[tokio::test]
    async fn complete_result_reports_nothing_missing() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = cas.put_bytes(b"present").await.unwrap();

        let result = result_with_output(digest);
        assert_eq!(
            missing_blobs(&cas, &result).await.unwrap(),
            [] as [Digest; 0]
        );
    }

    #[tokio::test]
    async fn evicted_output_blob_is_reported() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let digest = Digest::of_bytes(b"never stored");

        let result = result_with_output(digest.clone());
        assert_eq!(missing_blobs(&cas, &result).await.unwrap(), vec![digest]);
    }

    #[tokio::test]
    async fn missing_stdout_and_stderr_are_reported() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let present = cas.put_bytes(b"out").await.unwrap();

        let mut result = result_with_output(present);
        result.stdout_digest = Some(Digest::of_bytes(b"gone-stdout"));
        result.stderr_digest = Some(Digest::of_bytes(b"gone-stderr"));

        let missing = missing_blobs(&cas, &result).await.unwrap();
        assert_eq!(missing.len(), 2);
    }

    #[tokio::test]
    async fn duplicate_digests_are_reported_once() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let gone = Digest::of_bytes(b"gone");

        let mut result = result_with_output(gone.clone());
        result.output_files.push(OutputFile {
            path: "copy.txt".into(),
            digest: gone.clone(),
            is_executable: false,
        });
        result.stdout_digest = Some(gone.clone());

        assert_eq!(missing_blobs(&cas, &result).await.unwrap(), vec![gone]);
    }

    #[tokio::test]
    async fn nested_output_tree_leaf_is_reported() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();

        // A child directory referencing a blob that was never stored.
        let child = Directory {
            files: vec![FileNode {
                name: "leaf.txt".into(),
                digest: Digest::of_bytes(b"absent leaf"),
                is_executable: false,
            }],
            directories: vec![],
            symlinks: vec![],
        };
        let child_digest = crate::digest::digest_of(&child).unwrap();
        let root = Directory {
            files: vec![],
            directories: vec![DirectoryNode {
                name: "sub".into(),
                digest: child_digest,
            }],
            symlinks: vec![],
        };
        let tree = Tree {
            root,
            children: vec![child],
        };
        let tree_digest = cas
            .put_bytes(&tree.to_canonical_bytes().unwrap())
            .await
            .unwrap();

        let mut result = result_with_output(cas.put_bytes(b"fine").await.unwrap());
        result.output_directories = vec![OutputDirectory {
            path: "dist".into(),
            tree_digest,
            root_directory_digest: None,
        }];

        let missing = missing_blobs(&cas, &result).await.unwrap();
        assert_eq!(missing, vec![Digest::of_bytes(b"absent leaf")]);
    }

    #[tokio::test]
    async fn absent_tree_root_does_not_abort_the_check() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();

        let unstored_tree = Tree::default();
        let tree_digest = crate::digest::digest_of(&unstored_tree).unwrap();

        let mut result = result_with_output(Digest::of_bytes(b"also absent"));
        result.output_directories = vec![OutputDirectory {
            path: "dist".into(),
            tree_digest: tree_digest.clone(),
            root_directory_digest: None,
        }];

        let missing = missing_blobs(&cas, &result).await.unwrap();
        assert!(missing.contains(&tree_digest));
        assert!(missing.contains(&Digest::of_bytes(b"also absent")));
    }

    #[tokio::test]
    async fn a_tree_naming_an_entry_twice_is_rejected() {
        // Materialized in order, the second `app.js` would silently replace
        // the first; the entry must be refused instead.
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let first = cas.put_bytes(b"first").await.unwrap();
        let second = cas.put_bytes(b"second").await.unwrap();
        let root = Directory {
            files: vec![
                FileNode {
                    name: "app.js".into(),
                    digest: first,
                    is_executable: false,
                },
                FileNode {
                    name: "app.js".into(),
                    digest: second,
                    is_executable: false,
                },
            ],
            directories: vec![],
            symlinks: vec![],
        };
        let tree = Tree {
            root,
            children: vec![],
        };
        let tree_digest = cas
            .put_bytes(&tree.to_canonical_bytes().unwrap())
            .await
            .unwrap();

        let mut result = result_with_output(cas.put_bytes(b"fine").await.unwrap());
        result.output_directories = vec![OutputDirectory {
            path: "dist".into(),
            tree_digest,
            root_directory_digest: None,
        }];

        let error = missing_blobs(&cas, &result).await.unwrap_err();
        assert!(error.to_string().contains("more than once"), "{error}");
    }

    #[tokio::test]
    async fn a_missing_directory_blob_of_the_hierarchy_makes_the_result_dangling() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/a.txt"), b"a").unwrap();
        let built = crate::merkle::TreeStore::new(&cas, crate::links::LinkPolicy::contained())
            .build_output(&src)
            .await
            .unwrap();
        let mut result = result_with_output(cas.put_bytes(b"x").await.unwrap());
        result.output_files.clear();
        result.output_directories = vec![OutputDirectory {
            path: "out".into(),
            tree_digest: built.tree_digest.clone(),
            root_directory_digest: Some(built.root_directory_digest.clone()),
        }];
        assert_eq!(
            missing_blobs(&cas, &result).await.unwrap(),
            Vec::<Digest>::new()
        );
        let referenced = referenced_blobs(&cas, &result).await.unwrap();
        assert!(referenced.contains(&built.root_directory_digest));

        std::fs::remove_file(cas.blob_path(&built.root_directory_digest).unwrap()).unwrap();
        assert_eq!(
            missing_blobs(&cas, &result).await.unwrap(),
            vec![built.root_directory_digest]
        );
    }
    async fn tree_of_one_file(cas: &LocalCas, name: &str, content: &[u8]) -> (Digest, Digest) {
        let root = Directory {
            files: vec![FileNode {
                name: name.into(),
                digest: cas.put_bytes(content).await.unwrap(),
                is_executable: false,
            }],
            directories: vec![],
            symlinks: vec![],
        };
        let root_digest = crate::digest::digest_of(&root).unwrap();
        let tree = Tree {
            root,
            children: vec![],
        };
        let tree_digest = cas
            .put_bytes(&tree.to_canonical_bytes().unwrap())
            .await
            .unwrap();
        (tree_digest, root_digest)
    }

    #[tokio::test]
    async fn a_tree_and_a_root_that_name_different_directories_are_reported() {
        let tmp = TempDir::new().unwrap();
        let cas = LocalCas::open(tmp.path()).unwrap();
        let (alpha_tree, alpha_root) = tree_of_one_file(&cas, "f", b"alpha").await;
        let (beta_tree, beta_root) = tree_of_one_file(&cas, "f", b"beta").await;

        let mut result = result_with_output(cas.put_bytes(b"fine").await.unwrap());
        let output = |tree_digest: &Digest, root: Option<&Digest>| OutputDirectory {
            path: "dist".into(),
            tree_digest: tree_digest.clone(),
            root_directory_digest: root.cloned(),
        };

        // Both objects are valid and present; only the pair disagrees.
        result.output_directories = vec![output(&alpha_tree, Some(&beta_root))];
        assert_eq!(missing_blobs(&cas, &result).await.unwrap().len(), 1);
        assert_eq!(
            inconsistent_roots(&cas, &result).await.unwrap(),
            vec!["dist".to_string()]
        );

        // A matching pair, and an older result with no root, are not.
        result.output_directories = vec![output(&alpha_tree, Some(&alpha_root))];
        assert_eq!(
            inconsistent_roots(&cas, &result).await.unwrap(),
            Vec::<String>::new()
        );
        result.output_directories = vec![output(&beta_tree, None)];
        assert_eq!(
            inconsistent_roots(&cas, &result).await.unwrap(),
            Vec::<String>::new()
        );
    }
}
