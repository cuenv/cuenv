use super::store::{FileStamp, InfrastructurePrint, Store, digest, stamps};
use super::{AutoSync, AutoSyncMode, infrastructure_is_current};
use crate::commands::infrastructure::types::ImportScope;
use std::fs;
use std::path::Path;

#[test]
fn a_stamp_changes_when_a_file_is_written_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out.txt");
    assert_eq!(FileStamp::of(&file), FileStamp::Missing);
    fs::write(&file, "one").unwrap();
    let first = FileStamp::of(&file);
    assert_ne!(first, FileStamp::Missing);
    fs::write(&file, "three").unwrap();
    assert_ne!(FileStamp::of(&file), first);
    fs::remove_file(&file).unwrap();
    assert_eq!(FileStamp::of(&file), FileStamp::Missing);
}

#[test]
fn fingerprints_survive_a_reopen_of_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("generated.json");
    fs::write(&file, "{}").unwrap();
    {
        let mut store = Store::open(dir.path()).unwrap();
        store.prints.codegen.insert(
            "app".to_string(),
            super::CodegenPrint {
                config: digest(&("config", 1)),
                outputs: stamps([file.as_path()]),
            },
        );
        store.save();
    }
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(
        store.prints.codegen["app"].outputs,
        stamps([Path::new(&file)])
    );
    assert_eq!(store.prints.codegen["app"].config, digest(&("config", 1)));
}

#[test]
fn the_store_ignores_its_own_files_and_keeps_a_custom_ignore() {
    let dir = tempfile::tempdir().unwrap();
    let ignore = dir.path().join(".cuenv/.gitignore");
    {
        let store = Store::open(dir.path()).unwrap();
        store.save();
    }
    let written = fs::read_to_string(&ignore).unwrap();
    for entry in ["/.gitignore", "/autosync.json", "/autosync.lock", "/.tmp*"] {
        assert!(written.lines().any(|line| line == entry), "{entry} missing");
    }

    fs::write(&ignore, "custom\n").unwrap();
    drop(Store::open(dir.path()).unwrap());
    assert_eq!(fs::read_to_string(&ignore).unwrap(), "custom\n");
}

#[test]
fn a_disabled_process_claims_nothing() {
    let autosync = AutoSync::default();
    *autosync.mode.lock().unwrap() = AutoSyncMode::Write;
    assert!(autosync.claim(Path::new("/project")));
    assert!(!autosync.claim(Path::new("/project")), "only once per path");
    assert!(autosync.claim_rules());
    assert!(!autosync.claim_rules());
    autosync.disable();
    assert!(!autosync.claim(Path::new("/other")));
}

#[test]
fn scripts_only_keeps_the_scripts_file_and_respects_a_disabled_process() {
    let autosync = AutoSync::default();
    *autosync.mode.lock().unwrap() = AutoSyncMode::Write;
    autosync.scripts_only();
    assert_eq!(autosync.mode(), AutoSyncMode::Check);
    assert!(
        !autosync.claim_rules(),
        "rules and codegen outputs are not written"
    );

    autosync.disable();
    autosync.scripts_only();
    assert_eq!(autosync.mode(), AutoSyncMode::Off, "CUENV_AUTOSYNC=0 wins");
}

#[test]
fn a_digest_does_not_depend_on_map_order() {
    let mut first = std::collections::HashMap::new();
    let mut second = std::collections::HashMap::new();
    for key in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        first.insert(key.to_string(), key.len());
    }
    for key in ["h", "g", "f", "e", "d", "c", "b", "a"] {
        second.insert(key.to_string(), key.len());
    }
    assert_eq!(digest(&first), digest(&second));
}

#[test]
fn generated_infrastructure_types_are_current_until_something_changes() {
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("cuenv.lock");
    let provider = dir.path().join("provider.cue");
    fs::write(&lock, "version = 5").unwrap();
    fs::write(&provider, "package x").unwrap();
    let print = InfrastructurePrint {
        cuenv_version: "1.0.0".to_string(),
        files: stamps([lock.as_path(), provider.as_path()]),
    };

    assert!(!infrastructure_is_current(None, "1.0.0"), "never synced");
    assert!(infrastructure_is_current(Some(&print), "1.0.0"));
    assert!(
        !infrastructure_is_current(Some(&print), "1.1.0"),
        "a newer cuenv may render the types differently"
    );

    fs::write(&lock, "version = 5\n# pinned another release").unwrap();
    assert!(
        !infrastructure_is_current(Some(&print), "1.0.0"),
        "the lockfile changed"
    );

    let print = InfrastructurePrint {
        cuenv_version: "1.0.0".to_string(),
        files: stamps([lock.as_path(), provider.as_path()]),
    };
    fs::remove_file(&provider).unwrap();
    assert!(
        !infrastructure_is_current(Some(&print), "1.0.0"),
        "a generated provider file is missing, as on a fresh clone"
    );
}

#[test]
fn an_empty_generated_file_is_seeded_only_where_scriptdirs_is_declared() {
    let module = tempfile::tempdir().unwrap();
    let root = module.path();
    for (dir, text) in [
        ("ci", "package ci\nscriptDirs: [{path: \"s\"}]\n"),
        ("other", "package ci\nname: \"x\"\n"),
        ("foreign", "package app\nscriptDirs: [{path: \"s\"}]\n"),
        ("done", "package ci\nscriptDirs: [{path: \"s\"}]\n"),
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join("env.cue"), text).unwrap();
    }
    std::fs::write(root.join("done").join("scripts.gen.cue"), "package ci\n").unwrap();

    let seeded = super::seed_generated(root, "ci");

    assert_eq!(seeded, [root.join("ci").join("scripts.gen.cue")]);
    let text = std::fs::read_to_string(&seeded[0]).unwrap();
    assert!(text.contains("package ci") && text.contains("scripts: {}"));
    assert!(!root.join("other").join("scripts.gen.cue").exists());
    assert!(!root.join("foreign").join("scripts.gen.cue").exists());
}

const SOURCE: &str = "registry.terraform.io/hashicorp/random";
const GENERATED_HEADER: &str = "// Code generated by cuenv. DO NOT EDIT.";

/// A module pinning `random` at `version`/`digest` whose `env.cue` imports it.
fn module_pinning(version: &str, digest: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("cue.mod")).unwrap();
    std::fs::write(
        root.path().join("cue.mod/module.cue"),
        "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("cuenv.lock"),
        format!(
            "version = 6\n[infrastructure_providers.\"{SOURCE}\"]\nversion = \"{version}\"\nschema_digest = \"sha256:{digest}\"\n[infrastructure_providers.\"{SOURCE}\".platforms]\nlinux_amd64 = \"sha256:{digest}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        root.path().join("env.cue"),
        format!("package cuenv\nimport \"{SOURCE}/resources/random_id\"\n"),
    )
    .unwrap();
    root
}

/// The generated provider directory `module_pinning` expects, written as
/// cuenv itself renders it, so parsing it back is tested against real shape.
fn write_generated_provider(root: &Path, version: &str, digest: &str) {
    let directory = root.join("cue.mod/gen/registry.terraform.io/hashicorp/random");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("provider.cue"),
        format!(
            "{GENERATED_HEADER}\npackage random_provider\n\n#Provider: {{\n\tsource: \"{SOURCE}\"\n\tversion: \"{version}\"\n\tschemaDigest: \"sha256:{digest}\"\n\tconfiguration: #Configuration\n}}\n"
        ),
    )
    .unwrap();
}

fn executor_in_write_mode() -> crate::commands::CommandExecutor {
    let executor = crate::commands::CommandExecutor::new("cuenv".to_string());
    *executor.autosync.mode.lock().unwrap() = AutoSyncMode::Write;
    executor
}

/// An ordinary command never downloads or runs a provider: on a fresh clone
/// (no `cue.mod/gen`) it refuses with a message to run `cuenv sync`, instead
/// of fetching the pinned release itself.
#[test]
fn ordinary_evaluation_refuses_instead_of_fetching_missing_types() {
    let digest = "a".repeat(64);
    let root = module_pinning("3.9.1", &digest);
    let executor = executor_in_write_mode();

    let error = executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(root.path()))
        .unwrap_err();

    assert!(error.to_string().contains("cuenv sync"), "{error}");
    assert!(error.to_string().contains(SOURCE), "{error}");
    assert!(
        !root.path().join("cue.mod/gen").exists(),
        "an ordinary command must never download or run a provider"
    );
}

/// `cuenv sync` restores a project's own types itself; the read-only check,
/// which never restores anything, must not refuse one of its own steps
/// (such as reading CI config) just because that step runs before the
/// restoring step in the same invocation.
#[test]
fn skip_infrastructure_check_lets_cuenv_sync_run_before_restoring() {
    let digest = "a".repeat(64);
    let root = module_pinning("3.9.1", &digest);
    let executor = executor_in_write_mode();
    executor.autosync.skip_infrastructure_check();

    executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(root.path()))
        .unwrap();
    assert!(
        !root.path().join("cue.mod/gen").exists(),
        "skipping the check must not itself write anything"
    );
}

/// Generated types that already match the lock's pinned version and schema
/// digest need no `cuenv sync`.
#[test]
fn ordinary_evaluation_passes_when_generated_types_match_the_pin() {
    let digest = "a".repeat(64);
    let root = module_pinning("3.9.1", &digest);
    write_generated_provider(root.path(), "3.9.1", &digest);
    let executor = executor_in_write_mode();

    executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(root.path()))
        .unwrap();
}

/// Types generated for an older pin are stale, not merely "missing": a
/// `cuenv.lock` bump pulled in by `git pull` must not be silently
/// regenerated by an ordinary command either.
#[test]
fn ordinary_evaluation_refuses_stale_types_after_the_pin_changes() {
    let old_digest = "a".repeat(64);
    let new_digest = "b".repeat(64);
    let root = module_pinning("3.9.2", &new_digest);
    write_generated_provider(root.path(), "3.9.1", &old_digest);
    let executor = executor_in_write_mode();

    let error = executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(root.path()))
        .unwrap_err();

    assert!(error.to_string().contains("cuenv sync"), "{error}");
}

/// An import `cuenv.lock` does not pin at all is reported the same way,
/// without picking a version for it.
#[test]
fn ordinary_evaluation_refuses_an_unpinned_import() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("cue.mod")).unwrap();
    std::fs::write(
        root.path().join("cue.mod/module.cue"),
        "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    // A lockfile must exist for the check to run at all, but it pins
    // something other than what env.cue imports.
    let digest = "a".repeat(64);
    std::fs::write(
        root.path().join("cuenv.lock"),
        format!(
            "version = 6\n[infrastructure_providers.\"registry.terraform.io/hashicorp/other\"]\nversion = \"1.0.0\"\nschema_digest = \"sha256:{digest}\"\n[infrastructure_providers.\"registry.terraform.io/hashicorp/other\".platforms]\nlinux_amd64 = \"sha256:{digest}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        root.path().join("env.cue"),
        format!("package cuenv\nimport \"{SOURCE}/resources/random_id\"\n"),
    )
    .unwrap();
    let executor = executor_in_write_mode();

    let error = executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(root.path()))
        .unwrap_err();

    assert!(error.to_string().contains("cuenv sync"), "{error}");
    assert!(error.to_string().contains(SOURCE), "{error}");
}

/// A module without a lockfile, or one that pins nothing, is left to the
/// command's own evaluation: there is nothing for `cuenv sync` to do.
#[test]
fn ordinary_evaluation_does_nothing_without_a_lockfile() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("cue.mod")).unwrap();
    std::fs::write(
        root.path().join("cue.mod/module.cue"),
        "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    std::fs::write(root.path().join("env.cue"), "package cuenv\n").unwrap();
    let executor = executor_in_write_mode();

    executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(root.path()))
        .unwrap();
}

/// A single project's evaluation checks only its own CUE files: a sibling
/// project that imports a pinned provider whose types are missing must not
/// make an unrelated project's own evaluation refuse too.
#[test]
fn ordinary_evaluation_of_one_project_ignores_a_siblings_import() {
    let digest = "a".repeat(64);
    let root = module_pinning("3.9.1", &digest);
    // `module_pinning` writes the import into the module root's own env.cue;
    // move it to a sibling project directory instead.
    std::fs::remove_file(root.path().join("env.cue")).unwrap();
    let importer = root.path().join("infra");
    std::fs::create_dir_all(&importer).unwrap();
    std::fs::write(
        importer.join("env.cue"),
        format!("package cuenv\nimport \"{SOURCE}/resources/random_id\"\n"),
    )
    .unwrap();
    let unrelated = root.path().join("app");
    std::fs::create_dir_all(&unrelated).unwrap();
    std::fs::write(unrelated.join("env.cue"), "package cuenv\n").unwrap();
    let executor = executor_in_write_mode();

    executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(&unrelated))
        .unwrap();

    let error = executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Directory(&importer))
        .unwrap_err();
    assert!(error.to_string().contains("cuenv sync"), "{error}");

    let error = executor
        .ensure_infrastructure_types_current(root.path(), ImportScope::Module)
        .unwrap_err();
    assert!(error.to_string().contains("cuenv sync"), "{error}");
}

/// An import reached only through a shared local package, which a single
/// project's own-directory scan cannot see, still fails evaluation with
/// `cuenv sync`: CUE's own "cannot find package" for a pinned, generated
/// provider is reworded instead of left as a raw import error.
#[test]
fn a_missing_package_error_for_a_pinned_provider_is_reworded() {
    let root = module_pinning("3.9.1", &"a".repeat(64));
    let raw = cuenv_core::Error::configuration(format!(
        "CUE evaluation failed: import failed: cannot find package \"{SOURCE}/resources/random_id\": cannot find module providing package {SOURCE}/resources/random_id"
    ));

    let reworded = super::friendlier_missing_provider_error(Some(root.path()), raw);

    assert!(reworded.to_string().contains("cuenv sync"), "{reworded}");
    assert!(reworded.to_string().contains(SOURCE), "{reworded}");
}

/// The same "cannot find package" error for a provider `cuenv.lock` does not
/// pin at all still names `cuenv sync`, rather than suggesting a version to
/// pick.
#[test]
fn a_missing_package_error_for_an_unpinned_provider_is_reworded() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("cue.mod")).unwrap();
    std::fs::write(
        root.path().join("cue.mod/module.cue"),
        "module: \"example.test/mod\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .unwrap();
    let raw = cuenv_core::Error::configuration(format!(
        "CUE evaluation failed: import failed: cannot find package \"{SOURCE}/resources/random_id\""
    ));

    let reworded = super::friendlier_missing_provider_error(Some(root.path()), raw);

    assert!(reworded.to_string().contains("cuenv sync"), "{reworded}");
    assert!(reworded.to_string().contains("not pinned"), "{reworded}");
}

/// An error unrelated to a generated provider package, and one with no
/// module root at all, are returned unchanged.
#[test]
fn an_unrelated_error_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let message = "No 'env' field found in CUE package";

    let unchanged = super::friendlier_missing_provider_error(
        Some(root.path()),
        cuenv_core::Error::configuration(message),
    );
    assert_eq!(
        unchanged.to_string(),
        cuenv_core::Error::configuration(message).to_string()
    );

    let also_unchanged =
        super::friendlier_missing_provider_error(None, cuenv_core::Error::configuration(message));
    assert_eq!(
        also_unchanged.to_string(),
        cuenv_core::Error::configuration(message).to_string()
    );
}
