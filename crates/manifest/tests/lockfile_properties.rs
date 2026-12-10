//! Property tests for `cuenv.lock` loading and saving.
//!
//! `Lockfile::load` reads a file that is committed to the repository and so
//! can come from anyone who can open a pull request. It must never panic,
//! must refuse paths that point into git or cuenv internals however they are
//! spelled, and what it accepts must survive a save and a load unchanged.

use cuenv_manifest::lockfile::{
    INFRASTRUCTURE_DIGEST_CONTRACT_LOCKFILE_VERSION, LockedInfrastructureProvider,
    LockedVcsDependency, Lockfile, LockfileError,
};
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::path::Path;

fn load_text(dir: &Path, text: &str) -> Result<Option<Lockfile>, LockfileError> {
    let path = dir.join("cuenv.lock");
    std::fs::write(&path, text).map_err(|error| LockfileError::new(error.to_string()))?;
    Lockfile::load(&path)
}

fn hex(len: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(b"0123456789abcdef".to_vec()), len)
        .prop_map(|bytes| bytes.into_iter().map(char::from).collect())
}

fn sha256() -> impl Strategy<Value = String> {
    hex(64).prop_map(|digest| format!("sha256:{digest}"))
}

fn provider() -> impl Strategy<Value = LockedInfrastructureProvider> {
    (
        "[0-9]{1,2}\\.[0-9]{1,2}\\.[0-9]{1,2}",
        sha256(),
        prop::collection::btree_map("[a-z0-9]{1,8}_[a-z0-9]{1,8}", sha256(), 1..4),
    )
        .prop_map(
            |(version, schema_digest, platforms)| LockedInfrastructureProvider {
                version,
                schema_digest,
                platforms,
            },
        )
}

fn vcs_dependency() -> impl Strategy<Value = LockedVcsDependency> {
    (
        "https://[a-z]{1,8}\\.example/[a-z]{1,8}\\.git",
        "[a-z0-9.]{1,8}",
        hex(40),
        hex(40),
        any::<bool>(),
        "[A-Za-z0-9]{1,6}(/[A-Za-z0-9]{1,6}){0,2}",
    )
        .prop_map(
            |(url, reference, commit, tree, vendor, path)| LockedVcsDependency {
                url,
                reference,
                commit,
                tree,
                vendor,
                path,
                subdir: None,
                subtree: None,
                overlay: false,
                children: BTreeMap::new(),
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Arbitrary text is either refused with an error or parsed; it never panics.
    #[test]
    fn load_never_panics_on_arbitrary_text(text in "\\PC{0,512}") {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let _ = load_text(dir.path(), &text);
    }

    /// Mangled valid TOML is refused or parsed; it never panics.
    #[test]
    fn load_never_panics_on_truncated_lockfiles(
        providers in prop::collection::btree_map("[a-z./]{1,20}", provider(), 0..3),
        cut in 0usize..2048,
    ) {
        let lockfile = Lockfile {
            version: INFRASTRUCTURE_DIGEST_CONTRACT_LOCKFILE_VERSION,
            infrastructure_providers: providers,
            ..Lockfile::default()
        };
        let text = toml::to_string_pretty(&lockfile).expect("a lockfile serialises");
        let cut = text.char_indices().map(|(index, _)| index).nth(cut).unwrap_or(text.len());
        let dir = tempfile::tempdir().expect("a temporary directory");
        let _ = load_text(dir.path(), &text[..cut]);
    }

    /// What is saved loads back equal, and saving that again changes nothing.
    #[test]
    fn save_load_roundtrip(
        providers in prop::collection::btree_map("[a-z]{1,8}\\.[a-z]{2,4}/[a-z]{1,8}/[a-z]{1,8}", provider(), 0..3),
        vcs in prop::collection::btree_map("[a-z]{1,8}", vcs_dependency(), 0..3),
    ) {
        let lockfile = Lockfile {
            version: if providers.is_empty() { 4 } else { INFRASTRUCTURE_DIGEST_CONTRACT_LOCKFILE_VERSION },
            infrastructure_providers: providers,
            vcs,
            ..Lockfile::default()
        };
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("cuenv.lock");
        lockfile.save(&path).expect("a valid lockfile saves");
        let first = std::fs::read_to_string(&path).expect("the lockfile was written");
        let loaded = Lockfile::load(&path).expect("loads").expect("exists");
        prop_assert_eq!(&loaded, &lockfile);
        loaded.save(&path).expect("saves again");
        prop_assert_eq!(std::fs::read_to_string(&path).expect("read"), first);
    }

    /// A VCS path that names git internals is refused in any letter case:
    /// the default file systems on macOS and Windows treat `.GIT` as `.git`.
    #[test]
    fn vcs_path_never_reaches_git_internals(
        case in prop::collection::vec(any::<bool>(), 4),
        prefix in prop::option::of("[a-z]{1,6}"),
        suffix in prop::option::of("[a-z]{1,6}"),
    ) {
        let name: String = ".git"
            .chars()
            .zip(case)
            .map(|(c, upper)| if upper { c.to_ascii_uppercase() } else { c })
            .collect();
        let path = [prefix, Some(name), suffix].into_iter().flatten().collect::<Vec<_>>().join("/");
        let text = format!(
            "version = 4\n[vcs.dep]\nurl = \"https://example.test/r.git\"\nreference = \"main\"\ncommit = \"{c}\"\ntree = \"{c}\"\nvendor = false\npath = \"{path}\"\n",
            c = "a".repeat(40),
        );
        let dir = tempfile::tempdir().expect("a temporary directory");
        prop_assert!(load_text(dir.path(), &text).is_err(), "accepted vcs path {path}");
    }
}
