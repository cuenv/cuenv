use std::path::{Path, PathBuf};

use rscue_core::{FileSystem, MemoryFileSystem};
use rscue_loader::modload::{Registry, TidyError, update_versions};
use rscue_loader::module::Version;
use rscue_loader::{CueModFileParser, MODULE_FILE, ModFileParser, ModuleFile};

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

    fn module_versions(&self, _: &str) -> Result<Vec<String>, TidyError> {
        panic!("an exact version needs no tag listing");
    }
}

#[test]
fn update_returns_the_selected_graph_without_writing_module_files() {
    let root = Path::new("/app");
    let path = root.join(MODULE_FILE);
    let original = "module: \"example.com/main@v0\"\nlanguage: version: \"v0.18.0\"\n";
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

    let updated = update_versions(
        &fs,
        &CueModFileParser,
        root,
        &MemoryRegistry(&fs),
        &["example.com/dep@v0.1.0".into()],
    )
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
