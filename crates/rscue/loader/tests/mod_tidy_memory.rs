//! Tests.
use rscue_loader::modload::{CheckTidyArgs, TidyArgs};
use std::path::{Path, PathBuf};

use rscue_core::{FileSystem, MemoryFileSystem};
use rscue_loader::modfile::MODULE_FILE;
use rscue_loader::modload::{Registry, TidyError, TidyOptions, check_tidy, tidy};
use rscue_loader::module::Version;
use rscue_loader::{CueModFileParser, ModFileParser, ModuleFile};

struct FakeRegistry<'a>(&'a MemoryFileSystem);

impl Registry for FakeRegistry<'_> {
    fn fetch(&self, module: &Version) -> Result<PathBuf, TidyError> {
        let root = Path::new("/cache").join(module.to_string());
        if self.0.is_dir(&root) {
            Ok(root)
        } else {
            Err(TidyError::RegistryModule(format!(
                "module {module} not found"
            )))
        }
    }

    fn mod_file(&self, module: &Version) -> Result<ModuleFile, TidyError> {
        let path = self.fetch(module)?.join(MODULE_FILE);
        let source = self.0.read_to_string(&path)?;
        Ok(CueModFileParser.parse_strict(&path, &source)?)
    }

    fn module_versions(&self, _: &str) -> Result<Vec<String>, TidyError> {
        Ok(Vec::new())
    }
}

#[test]
fn tidy_memory_filesystem_matches_go() {
    let root = Path::new("/app");
    let module_file = root.join(MODULE_FILE);
    let fs = MemoryFileSystem::new()
        .with_file(
            &module_file,
            concat!(
                "module: \"example.org/tidy-main@v0\"\n",
                "language: version: \"v0.18.0\"\n",
                "deps: \"example.org/tidy-dep@v0\": v: \"v0.2.0\"\n",
                "deps: \"example.org/tidy-unused@v0\": v: \"v0.1.0\"\n",
            ),
        )
        .with_file(
            root.join("main.cue"),
            "package main\nimport \"example.org/tidy-dep/pkg@v0\"\nx: pkg.x\n",
        )
        .with_file(
            "/cache/example.org/tidy-dep@v0.2.0/cue.mod/module.cue",
            concat!(
                "module: \"example.org/tidy-dep@v0\"\n",
                "language: version: \"v0.18.0\"\n",
                "deps: \"example.org/tidy-leaf@v0\": v: \"v0.3.0\"\n",
            ),
        )
        .with_file(
            "/cache/example.org/tidy-dep@v0.2.0/pkg/pkg.cue",
            "package pkg\nimport \"example.org/tidy-leaf/pkg@v0\"\nx: pkg.x\n",
        )
        .with_file(
            "/cache/example.org/tidy-leaf@v0.3.0/cue.mod/module.cue",
            "module: \"example.org/tidy-leaf@v0\"\nlanguage: version: \"v0.18.0\"\n",
        )
        .with_file(
            "/cache/example.org/tidy-leaf@v0.3.0/pkg/pkg.cue",
            "package pkg\nx: 1\n",
        )
        .with_file(
            "/cache/example.org/tidy-unused@v0.1.0/cue.mod/module.cue",
            "module: \"example.org/tidy-unused@v0\"\nlanguage: version: \"v0.18.0\"\n",
        );
    let registry = FakeRegistry(&fs);
    let options = TidyOptions::default();

    let result = tidy(TidyArgs {
        fs: &fs,
        parser: &CueModFileParser,
        root,
        registry: &registry,
        options: Some(&options),
    })
    .unwrap();
    let contents = result.module.unwrap().format_checked().unwrap();
    // Captured with Go cue v0.18.0 mod tidy using these versions in a pre-populated cache.
    assert_eq!(
        contents,
        concat!(
            "module: \"example.org/tidy-main@v0\"\n",
            "language: version: \"v0.18.0\"\n",
            "deps: {\n",
            "\t\"example.org/tidy-dep@v0\": v:  \"v0.2.0\"\n",
            "\t\"example.org/tidy-leaf@v0\": v: \"v0.3.0\"\n",
            "}\n",
        ),
    );
    assert!(result.local.is_none());
    fs.add_file(&module_file, contents);
    check_tidy(CheckTidyArgs {
        fs: &fs,
        parser: &CueModFileParser,
        root,
        registry: &registry,
        options: Some(&options),
    })
    .unwrap();
}
