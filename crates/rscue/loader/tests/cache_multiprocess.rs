//! Several `rscue` processes loading the same registry module into one shared cache must not race:
//! one downloads and extracts under the per-version lock, the rest reuse its result.
//!
//! The test re-runs this test binary as child processes (`child_loads_shared_module`), each of
//! which loads a package through `CuePackageLoader` + `UreqOciRegistryClient` + `MockRegistry`.
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use rscue_loader::loader::{
    CueModuleRegistryNewArgs, CuePackageLoaderNewArgs, PackageLoaderLoadPackageArgs,
};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use rscue_core::{InMemorySourceMap, OsFileSystem, VecDiagnosticSink};
use rscue_loader::testing::MockRegistry;
use rscue_loader::{
    CueCacheLayout, CueModFileParser, CueModuleRegistry, CuePackageLoader, CueRegistryConfig,
    DefaultBuildFilter, FastHeaderScanner, LoadOptions, PackageLoader, UreqOciRegistryClient,
    remove_cache_dir,
};

const CHILD_ENV: &str = "RSCUE_TEST_CACHE_CHILD";
const MODULE: &str = "example.com/shared";
const VERSION: &str = "v0.1.0";
const CHILDREN: usize = 6;

/// Child-process entry point; a no-op unless spawned by the parent test.
#[test]
#[expect(
    clippy::similar_names,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn child_loads_shared_module() {
    let Ok(spec) = std::env::var(CHILD_ENV) else {
        return;
    };
    let mut parts = spec.split('\n');
    let (Some(registry_host), Some(work_dir), Some(cache_dir)) =
        (parts.next(), parts.next(), parts.next())
    else {
        panic!("malformed {CHILD_ENV}");
    };

    let client = UreqOciRegistryClient::with_environment(
        CueRegistryConfig::parse(registry_host).unwrap(),
        rscue_loader::auth::Environment::from_vars([(
            "CUE_CONFIG_DIR",
            "/nonexistent/rscue-test-config",
        )]),
    );
    let registry = CueModuleRegistry::new(CueModuleRegistryNewArgs {
        fs: OsFileSystem,
        mod_parser: CueModFileParser,
        registry: client,
        allow_disk_cache_write: true,
    });
    let mut loader = CuePackageLoader::new(CuePackageLoaderNewArgs {
        registry,
        scanner: FastHeaderScanner,
        mod_parser: CueModFileParser,
        filter: DefaultBuildFilter,
    });
    let cache = CueCacheLayout::from_cue_cache_dir(cache_dir);
    let options = LoadOptions {
        cache_roots: vec![cache.clone()],
        writable_cache: Some(cache),
        ..Default::default()
    };
    let loaded = loader
        .load_package(PackageLoaderLoadPackageArgs {
            working_dir: Path::new(work_dir),
            target: ".",
            options: &options,
            source_map: &mut InMemorySourceMap::new(),
            diagnostics: &mut VecDiagnosticSink::new(),
        })
        .unwrap();
    assert!(loaded.get("example.com/shared@v0").is_some());
}

#[test]
fn concurrent_processes_share_one_download() {
    if std::env::var(CHILD_ENV).is_ok() {
        return;
    }
    let root = TempRoot::new();
    let (work_dir, cache_dir) = (root.0.join("work"), root.0.join("cache"));
    write_consumer(&work_dir);

    let registry = MockRegistry::start();
    registry.push_module(
        MODULE,
        VERSION,
        &[
            (
                "cue.mod/module.cue",
                "module: \"example.com/shared@v0\"\nlanguage: version: \"v0.18.0\"\n",
            ),
            ("shared.cue", "package shared\nval: \"from-registry\"\n"),
        ],
    );
    // Long enough that unserialized children would all miss the cache and download.
    registry.set_response_delay(Duration::from_millis(200));

    let spec = format!(
        "{}\n{}\n{}",
        registry.host(),
        work_dir.display(),
        cache_dir.display()
    );
    // Spawn every child before waiting on any, so they genuinely overlap.
    let outputs: Vec<_> = (0..CHILDREN)
        .map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child_loads_shared_module", "--test-threads=1"])
                .env(CHILD_ENV, &spec)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();

    for output in &outputs {
        assert!(
            output.status.success(),
            "child failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let manifest_fetches = registry
        .requests()
        .iter()
        .filter(|r| r.as_str() == format!("GET /v2/{MODULE}/manifests/{VERSION}"))
        .count();
    let cache = CueCacheLayout::from_cue_cache_dir(&cache_dir);
    let extracted = cache.extract_dir(MODULE, VERSION).unwrap();
    let partial = cache.download_file(MODULE, VERSION, "partial").unwrap();
    let shared = std::fs::read_to_string(extracted.join("shared.cue"));

    assert_eq!(manifest_fetches, 1);
    assert!(!partial.exists());
    assert_eq!(shared.unwrap(), "package shared\nval: \"from-registry\"\n");
}

fn write_consumer(work_dir: &Path) {
    std::fs::create_dir_all(work_dir.join("cue.mod")).unwrap();
    std::fs::write(
        work_dir.join("cue.mod/module.cue"),
        format!(
            "module: \"example.com/consumer\"\nlanguage: version: \"v0.18.0\"\ndeps: \"{MODULE}@v0\": v: \"{VERSION}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        work_dir.join("main.cue"),
        format!("package consumer\nimport \"{MODULE}\"\nx: shared.val\n"),
    )
    .unwrap();
}

/// Temporary test root, removed (read-only cache directories included) even if an assertion fails.
struct TempRoot(std::path::PathBuf);

impl TempRoot {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rscue-cache-mp-{}", std::process::id()));
        let _ = remove_cache_dir(&root);
        Self(root)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = remove_cache_dir(&self.0);
    }
}
