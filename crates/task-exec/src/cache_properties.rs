//! Property tests for the action key: it is a function of what the task
//! declares and nothing else.

use super::{BuildActionInput, CacheOutcome, Digest, TaskCacheConfig};
use crate::{Input, Task, TaskCacheMode, TaskCachePolicy};
use cuenv_cas::{LocalActionCache, LocalCas};
use cuenv_core::environment::Environment;
use cuenv_vcs::WalkHasher;
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn make_cache(root: &Path) -> TaskCacheConfig {
    TaskCacheConfig {
        cas: Arc::new(LocalCas::open(root).expect("open cas")),
        action_cache: Arc::new(LocalActionCache::open(root).expect("open action cache")),
        vcs_hasher: Arc::new(WalkHasher::new(root)),
        vcs_hasher_root: root.to_path_buf(),
        action_semantics_version: 1,
        runtime_identity_properties: BTreeMap::new(),
        cache_disabled_reason: None,
        project_runtime: None,
        secret_salt: Some("test-salt".to_string()),
        mode_override: None,
        cache_root: root.to_path_buf(),
        publisher: None,
    }
}

fn task_reading(declared: &[String]) -> Task {
    Task {
        command: "echo".to_string(),
        args: vec!["hi".to_string()],
        inputs: declared.iter().cloned().map(Input::Path).collect(),
        cache: Some(TaskCachePolicy {
            mode: TaskCacheMode::ReadWrite,
            max_age: None,
        }),
        ..Task::default()
    }
}

fn action_key(root: &Path, task: &Task) -> Digest {
    let cache = make_cache(root);
    let env = Environment::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let outcome = runtime
        .block_on(super::build_action(BuildActionInput {
            task,
            task_name: "t",
            environment: &env,
            cache: &cache,
            workdir: root,
            project_root: root,
            module_root: &cache.vcs_hasher_root,
        }))
        .expect("build action");
    match outcome {
        CacheOutcome::Eligible(eligible) => eligible.digest,
        CacheOutcome::Skipped { reason, .. } => panic!("task must be eligible, got {reason:?}"),
    }
}

fn write_all(root: &Path, files: &BTreeMap<String, Vec<u8>>) {
    for (name, content) in files {
        fs::write(root.join(name), content).expect("write file");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Whatever undeclared files exist, and however they change, the key of a
    /// task that declares only `declared.txt` stays the same, and an
    /// identical rerun produces the same key.
    #[test]
    fn undeclared_files_never_change_the_action_key(
        declared in proptest::collection::vec(any::<u8>(), 0..32),
        before in proptest::collection::btree_map("u[a-z]{1,6}\\.txt", proptest::collection::vec(any::<u8>(), 0..16), 0..4),
        after in proptest::collection::btree_map("u[a-z]{1,6}\\.txt", proptest::collection::vec(any::<u8>(), 0..16), 0..4),
    ) {
        let tmp = TempDir::new().expect("tempdir");
        fs::write(tmp.path().join("declared.txt"), &declared).expect("write declared");
        let task = task_reading(&["declared.txt".to_string()]);

        write_all(tmp.path(), &before);
        let first = action_key(tmp.path(), &task);
        prop_assert_eq!(&first, &action_key(tmp.path(), &task));

        write_all(tmp.path(), &after);
        fs::write(tmp.path().join("unew-extra.txt"), b"x").expect("write extra");
        prop_assert_eq!(first, action_key(tmp.path(), &task));
    }

    /// Any change to a declared input changes the key, so a stale hit is
    /// impossible.
    #[test]
    fn a_declared_input_change_always_changes_the_action_key(
        first in proptest::collection::vec(any::<u8>(), 0..32),
        second in proptest::collection::vec(any::<u8>(), 0..32),
    ) {
        prop_assume!(first != second);
        let tmp = TempDir::new().expect("tempdir");
        let task = task_reading(&["declared.txt".to_string()]);

        fs::write(tmp.path().join("declared.txt"), &first).expect("write first");
        let before = action_key(tmp.path(), &task);
        fs::write(tmp.path().join("declared.txt"), &second).expect("write second");
        prop_assert_ne!(before, action_key(tmp.path(), &task));
    }
}
