//! Tests.
use rscue_loader::loader::{PackageLoaderLoadArgsArgs, PackageLoaderLoadPackageArgs};
use std::path::{Path, PathBuf};

use rscue_core::{DiagnosticSink, InMemorySourceMap, OsFileSystem, SourceMap, VecDiagnosticSink};
use rscue_loader::{
    CueCacheLayout, CueModFileParser, CuePackageLoader, DefaultBuildFilter, DefaultCueLoader,
    FastHeaderScanner, LoadOptions, LoaderError, OfflineRegistryClient, PackageLoader,
};

const RAWKODE_ACADEMY: &str = "/home/antigravity/fixtures/rawkode-academy";
const CUENV: &str = "/home/antigravity/fixtures/cuenv";

fn offline_os_loader() -> CuePackageLoader<
    OsFileSystem,
    FastHeaderScanner,
    CueModFileParser,
    DefaultBuildFilter,
    OfflineRegistryClient,
> {
    CuePackageLoader::with_offline_fs(OsFileSystem)
}

fn cache_options() -> LoadOptions {
    let mut opts = LoadOptions::default();
    if let Some(cache) = CueCacheLayout::discover_from_env() {
        opts.cache_roots = vec![cache];
    }
    opts
}

#[test]
fn rawkode_academy_root_and_cuenv_v0_86_0_resolution() {
    let root = Path::new(RAWKODE_ACADEMY);
    if !root.is_dir() {
        return;
    }

    let mut loader = offline_os_loader();
    let mut sm = InMemorySourceMap::new();
    let mut diags = VecDiagnosticSink::new();
    let opts = cache_options();

    let res = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: ".",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    assert!(
        !diags.has_errors(),
        "diagnostics: {:?}",
        diags.diagnostics()
    );

    let pkg = res.primary().unwrap();
    assert_eq!(pkg.package_name.as_deref(), Some("cuenv"));
    assert_eq!(
        pkg.module_path.as_deref(),
        Some("github.com/rawkode-academy/rawkode-academy")
    );
    let root_files: Vec<&Path> = pkg.files.iter().map(|f| f.path.as_path()).collect();
    assert_eq!(root_files, vec![root.join("env.cue").as_path()]);

    // Verify full dependency resolution against cached github.com/cuenv/cuenv@v0.86.0
    let schema = res.get("github.com/cuenv/cuenv/schema@v0").unwrap();
    assert_eq!(schema.module_version.as_deref(), Some("v0.86.0"));
    assert_eq!(schema.files.len(), 27);
    assert!(schema.stdlib_imports.contains(&"strings".to_owned()));
    assert!(
        schema
            .package_imports
            .contains(&"github.com/cuenv/cuenv/schema/codegen@v0".to_owned())
    );

    let codegen = res.get("github.com/cuenv/cuenv/schema/codegen@v0").unwrap();
    assert_eq!(codegen.module_version.as_deref(), Some("v0.86.0"));
    assert_eq!(codegen.files.len(), 1);

    let contributors = res
        .get("github.com/cuenv/cuenv/contrib/contributors@v0")
        .unwrap();
    assert_eq!(contributors.module_version.as_deref(), Some("v0.86.0"));
    assert_eq!(contributors.files.len(), 12);

    let nix = res.get("github.com/cuenv/cuenv/contrib/nix@v0").unwrap();
    assert_eq!(nix.module_version.as_deref(), Some("v0.86.0"));
    assert_eq!(nix.files.len(), 1);

    // Every loaded file is registered in SourceMap with readable source
    for p in &res.packages {
        for f in &p.files {
            assert!(sm.get_file(f.file_id).is_some());
        }
    }
}

#[test]
fn rawkode_academy_projects_rawkode_academy_ancestor_inheritance() {
    let root = Path::new(RAWKODE_ACADEMY);
    if !root.is_dir() {
        return;
    }
    let mut loader = DefaultCueLoader::default();
    let mut sm = InMemorySourceMap::new();
    let mut diags = VecDiagnosticSink::new();
    let opts = cache_options();

    // Load both without trailing slash and with trailing slash (`.academy` in dirname!)
    for target in ["./projects/rawkode.academy", "./projects/rawkode.academy/"] {
        let res = loader
            .load_package(PackageLoaderLoadPackageArgs {
                working_dir: root,
                target,
                options: &opts,
                source_map: &mut sm,
                diagnostics: &mut diags,
            })
            .unwrap();
        assert!(
            !diags.has_errors(),
            "diagnostics: {:?}",
            diags.diagnostics()
        );

        let pkg = res.primary().unwrap();
        assert_eq!(pkg.package_name.as_deref(), Some("cuenv"));
        assert_eq!(pkg.module_root.as_deref(), Some(root));

        let files: Vec<PathBuf> = pkg.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            files,
            vec![
                root.join("env.cue"),
                root.join("projects/env.cue"),
                root.join("projects/rawkode.academy/env.cue"),
            ]
        );

        // Inherited root env.cue brings in contrib/contributors and contrib/nix,
        // while projects/env.cue and projects/rawkode.academy/env.cue bring in schema.
        assert!(res.get("github.com/cuenv/cuenv/schema@v0").is_some());
        assert!(
            res.get("github.com/cuenv/cuenv/contrib/contributors@v0")
                .is_some()
        );
        assert!(res.get("github.com/cuenv/cuenv/contrib/nix@v0").is_some());
    }
}

#[test]
fn rawkode_academy_tartan_submodule_isolation_and_self_import() {
    let root = Path::new(RAWKODE_ACADEMY);
    if !root.is_dir() {
        return;
    }
    let tartan_root = root.join("projects/tartan/cue/types");

    let mut loader = offline_os_loader();
    let mut sm = InMemorySourceMap::new();
    let mut diags = VecDiagnosticSink::new();
    let opts = cache_options();

    let res = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: "./projects/tartan/cue/types",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    assert!(!diags.has_errors());

    let pkg = res.primary().unwrap();
    assert_eq!(pkg.package_name.as_deref(), Some("types"));
    assert_eq!(pkg.module_root.as_deref(), Some(tartan_root.as_path()));
    assert_eq!(
        pkg.module_path.as_deref(),
        Some("tartan.rawkode.academy/types@v0")
    );
    assert_eq!(
        pkg.files
            .iter()
            .map(|f| f.path.as_path())
            .collect::<Vec<_>>(),
        vec![tartan_root.join("types.cue").as_path()]
    );
    assert_eq!(
        pkg.stdlib_imports,
        vec!["list".to_owned(), "strings".to_owned(), "time".to_owned()]
    );

    // Loading a testdata file inside the tartan submodule resolves `import "tartan.rawkode.academy/types"`
    let test_res = loader
        .load_args(PackageLoaderLoadArgsArgs {
            working_dir: &tartan_root,
            args: &["./testdata/valid/boolean.cue"],
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    let test_pkg = test_res.primary().unwrap();
    assert_eq!(test_pkg.package_name.as_deref(), Some("test"));
    let types_dep = test_res.get("tartan.rawkode.academy/types").unwrap();
    assert_eq!(types_dep.files.len(), 1);
    assert_eq!(types_dep.files[0].path, tartan_root.join("types.cue"));
}

#[test]
fn rawkode_academy_direct_external_package_target() {
    let root = Path::new(RAWKODE_ACADEMY);
    if !root.is_dir() {
        return;
    }
    let mut loader = offline_os_loader();
    let mut sm = InMemorySourceMap::new();
    let mut diags = VecDiagnosticSink::new();
    let opts = cache_options();

    let res = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: "github.com/cuenv/cuenv/schema",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    assert!(!diags.has_errors());
    let pkg = res.primary().unwrap();
    assert_eq!(pkg.package_name.as_deref(), Some("schema"));
    assert_eq!(pkg.module_version.as_deref(), Some("v0.86.0"));
    assert_eq!(pkg.files.len(), 27);
}

#[test]
fn cuenv_packages_pkg_selectors_dotfiles_and_self_imports() {
    let root = Path::new(CUENV);
    if !root.is_dir() {
        return;
    }

    let mut loader = offline_os_loader();
    let mut sm = InMemorySourceMap::new();
    let mut diags = VecDiagnosticSink::new();
    let opts = cache_options();

    // `.` without qualifier fails because both `package cuenv` and `package cuetty` exist in root
    let err = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: ".",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap_err();
    assert!(matches!(err, LoaderError::MultiplePackages { .. }));

    // `.:cuenv` excludes `.rules.cue` and loads `env.cue` + all self-imports
    diags.clear();
    let cuenv_res = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: ".:cuenv",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    assert!(
        !diags.has_errors(),
        "diagnostics: {:?}",
        diags.diagnostics()
    );
    let cuenv_pkg = cuenv_res.primary().unwrap();
    assert_eq!(cuenv_pkg.package_name.as_deref(), Some("cuenv"));
    assert_eq!(
        cuenv_pkg
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect::<Vec<_>>(),
        vec![root.join("env.cue").as_path()]
    );
    assert!(
        cuenv_pkg
            .ignored_files
            .iter()
            .any(|i| i.path.file_name().and_then(|n| n.to_str()) == Some(".rules.cue"))
    );
    assert!(cuenv_res.get("github.com/cuenv/cuenv/schema").is_some());
    assert!(
        cuenv_res
            .get("github.com/cuenv/cuenv/schema/codegen")
            .is_some()
    );
    assert!(
        cuenv_res
            .get("github.com/cuenv/cuenv/contrib/codecov")
            .is_some()
    );

    // `.:cuetty` loads `cuetty.cue`
    let cuetty_res = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: ".:cuetty",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    assert_eq!(
        cuetty_res
            .primary()
            .unwrap()
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect::<Vec<_>>(),
        vec![root.join("cuetty.cue").as_path()]
    );

    // Explicit `.rules.cue` loads dotfile and resolves `schema/rules`
    let rules_res = loader
        .load_args(PackageLoaderLoadArgsArgs {
            working_dir: root,
            args: &[".rules.cue"],
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    let rules_pkg = rules_res.primary().unwrap();
    assert_eq!(rules_pkg.package_name.as_deref(), Some("cuenv"));
    assert_eq!(
        rules_pkg
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect::<Vec<_>>(),
        vec![root.join(".rules.cue").as_path()]
    );
    let schema_rules = rules_res
        .get("github.com/cuenv/cuenv/schema/rules")
        .unwrap();
    assert_eq!(schema_rules.files.len(), 4);

    // `./examples/env-basic` loads `env.cue` and excludes `.rules.cue`
    let ex_res = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: root,
            target: "./examples/env-basic",
            options: &opts,
            source_map: &mut sm,
            diagnostics: &mut diags,
        })
        .unwrap();
    let ex_pkg = ex_res.primary().unwrap();
    assert_eq!(ex_pkg.package_name.as_deref(), Some("examples"));
    assert_eq!(
        ex_pkg
            .files
            .iter()
            .map(|f| f.path.as_path())
            .collect::<Vec<_>>(),
        vec![root.join("examples/env-basic/env.cue").as_path()]
    );
    assert_eq!(
        ex_res
            .get("github.com/cuenv/cuenv/schema")
            .unwrap()
            .files
            .len(),
        27
    );
}
