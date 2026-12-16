//! Tests.
#![expect(
    clippy::panic,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]
use rscue_loader::modload::UpdateVersionsArgs;
use std::path::{Path, PathBuf};

use rscue_core::{FileSystem, MemoryFileSystem};
use rscue_loader::modload::{Registry, TidyError, update_versions};
use rscue_loader::module::{Version, split_package_version};
use rscue_loader::{CueModFileParser, MODULE_FILE, ModFileParser, ModuleFile, semver};

const MAIN: &str = "module: \"example.com/main@v0\"\nlanguage: version: \"v0.18.0\"\n";
const DEP: &str = "module: \"example.com/dep@v0\"\nlanguage: version: \"v0.18.0\"\n";
const DEP_V0_2: &str = "deps: \"example.com/dep@v0\": v: \"v0.2.0\"\n";

struct MemoryRegistry<'a>(&'a MemoryFileSystem);

impl Registry for MemoryRegistry<'_> {
    fn fetch(&self, _: &Version) -> Result<PathBuf, TidyError> {
        panic!("mod get only needs module files");
    }

    fn mod_file(&self, module: &Version) -> Result<ModuleFile, TidyError> {
        let path = Path::new("/cache")
            .join(module.to_string())
            .join(MODULE_FILE);
        let source = self.0.read_to_string(&path)?;
        Ok(CueModFileParser.parse_strict(&path, &source)?)
    }

    fn module_versions(&self, path: &str) -> Result<Vec<String>, TidyError> {
        let (base, major, has_major) = split_package_version(path);
        let (parent, name) = base.rsplit_once('/').unwrap_or(("", base));
        let parent = Path::new("/cache").join(parent);
        if !self.0.is_dir(&parent) {
            return Ok(Vec::new());
        }
        let prefix = format!("{name}@");
        let mut versions: Vec<_> = self
            .0
            .read_dir(&parent)?
            .into_iter()
            .filter(|entry| self.0.is_file(&entry.path.join(MODULE_FILE)))
            .filter_map(|entry| entry.file_name.strip_prefix(&prefix).map(str::to_owned))
            .filter(|v| semver::is_valid(v) && (!has_major || semver::major(v) == major))
            .collect();
        semver::sort(&mut versions);
        Ok(versions)
    }
}

#[test]
fn update_returns_the_selected_graph_without_writing_module_files() {
    let root = Path::new("/app");
    let path = root.join(MODULE_FILE);
    let original = MAIN;
    let fs = MemoryFileSystem::new()
        .with_file(&path, original)
        .with_file(
            "/cache/example.com/dep@v0.1.0/cue.mod/module.cue",
            concat!(
                "module: \"example.com/dep@v0\"\n",
                "language: version: \"v0.18.0\"\n",
                "deps: \"example.com/leaf@v0\": v: \"v0.2.0\"\n",
            ),
        )
        .with_file(
            "/cache/example.com/leaf@v0.2.0/cue.mod/module.cue",
            "module: \"example.com/leaf@v0\"\nlanguage: version: \"v0.18.0\"\n",
        );

    let updated = update_versions(UpdateVersionsArgs {
        fs: &fs,
        parser: &CueModFileParser,
        root,
        registry: &MemoryRegistry(&fs),
        queries: &["example.com/dep@v0.1.0".into()],
    })
    .unwrap();
    // Captured with cue v0.18.0 mod get and a fresh cache seeded with these module files.
    assert_eq!(
        updated.format(),
        concat!(
            "module: \"example.com/main@v0\"\n",
            "language: version: \"v0.18.0\"\n",
            "deps: {\n",
            "\t\"example.com/dep@v0\": v:  \"v0.1.0\"\n",
            "\t\"example.com/leaf@v0\": v: \"v0.2.0\"\n",
            "}\n",
        ),
    );
    assert_eq!(fs.read_to_string(&path).unwrap(), original);
}

#[test]
fn update_resolves_major_and_latest_queries() {
    let root = Path::new("/app");
    let path = root.join(MODULE_FILE);
    let fs = MemoryFileSystem::new().with_file(&path, MAIN);
    for (version, major) in [
        ("v0.1.0", "v0"),
        ("v0.2.0", "v0"),
        ("v0.10.0", "v0"),
        ("v1.0.0", "v1"),
        ("v2.0.0-beta.2", "v2"),
    ] {
        fs.add_file(
            format!("/cache/example.com/dep@{version}/{MODULE_FILE}"),
            format!("module: \"example.com/dep@{major}\"\nlanguage: version: \"v0.18.0\"\n"),
        );
    }

    let registry = MemoryRegistry(&fs);
    // cue v0.18.0 prefers a stable release for latest, even with a higher prerelease available.
    for (query, dependency) in [
        (
            "example.com/dep@v0",
            "deps: \"example.com/dep@v0\": v: \"v0.10.0\"\n",
        ),
        (
            "example.com/dep@latest",
            "deps: \"example.com/dep@v1\": v: \"v1.0.0\"\n",
        ),
    ] {
        let updated = update_versions(UpdateVersionsArgs {
            fs: &fs,
            parser: &CueModFileParser,
            root,
            registry: &registry,
            queries: &[query.into()],
        })
        .unwrap();
        assert_eq!(updated.format(), format!("{MAIN}{dependency}"), "{query}");
        assert_eq!(fs.read_to_string(&path).unwrap(), MAIN);
    }
}

#[test]
fn update_can_downgrade_a_direct_requirement() {
    let root = Path::new("/app");
    let path = root.join(MODULE_FILE);
    let original = format!("{MAIN}{DEP_V0_2}");
    let fs = MemoryFileSystem::new()
        .with_file(&path, &original)
        .with_file("/cache/example.com/dep@v0.1.0/cue.mod/module.cue", DEP)
        .with_file("/cache/example.com/dep@v0.2.0/cue.mod/module.cue", DEP);

    let updated = update_versions(UpdateVersionsArgs {
        fs: &fs,
        parser: &CueModFileParser,
        root,
        registry: &MemoryRegistry(&fs),
        queries: &["example.com/dep@v0.1.0".into()],
    })
    .unwrap();
    assert_eq!(
        updated.format(),
        format!("{MAIN}deps: \"example.com/dep@v0\": v: \"v0.1.0\"\n")
    );
    assert_eq!(fs.read_to_string(&path).unwrap(), original);
}

#[test]
fn update_reports_a_conflicting_requirement() {
    let root = Path::new("/app");
    let path = root.join(MODULE_FILE);
    let original = format!("{MAIN}deps: \"example.com/top@v0\": v: \"v0.1.0\"\n{DEP_V0_2}");
    let fs = MemoryFileSystem::new()
        .with_file(&path, &original)
        .with_file("/cache/example.com/dep@v0.1.0/cue.mod/module.cue", DEP)
        .with_file("/cache/example.com/dep@v0.2.0/cue.mod/module.cue", DEP)
        .with_file(
            "/cache/example.com/top@v0.1.0/cue.mod/module.cue",
            format!("module: \"example.com/top@v0\"\nlanguage: version: \"v0.18.0\"\n{DEP_V0_2}"),
        );

    let error = update_versions(UpdateVersionsArgs {
        fs: &fs,
        parser: &CueModFileParser,
        root,
        registry: &MemoryRegistry(&fs),
        queries: &["example.com/dep@v0.1.0".into()],
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "other requirements prevent changing module example.com/dep@v0 to version v0.1.0 (actual selected version: v0.2.0)"
    );
    assert_eq!(fs.read_to_string(&path).unwrap(), original);
}
