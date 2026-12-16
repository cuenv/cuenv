//! `ModuleEvalOptions::unify`: other directories' instance of the evaluated
//! package is unified into it.
//!
//! Unifying two instances of one package is unifying the files of both, so
//! the files of each source join the files of the evaluated package.

use std::path::Path;

use rscue_core::{InMemorySourceMap, VecDiagnosticSink};
use rscue_loader::{
    DefaultCueLoader, LoadOptions, LoadResult, PackageLoader, PackageLoaderLoadArgsArgs,
};

use super::declared_packages;
use super::plan::Plan;
use crate::error::{CueEngineError, Result};

/// Loads each source's instance of `package` and joins its files to the
/// package `loaded` evaluates. A directory that is absent or holds other
/// packages contributes nothing; any other failure to load is an error, so
/// it is never lost silently.
pub(super) fn join_sources(
    plan: &Plan,
    loaded: &mut LoadResult,
    source_map: &mut InMemorySourceMap,
) -> Result<()> {
    let Some(package) = plan.package.as_deref() else {
        return Ok(());
    };
    let Some(&target) = loaded.roots.first() else {
        return Ok(());
    };
    for source in &plan.unify {
        let directory = std::path::absolute(Path::new(&source.dir)).map_err(|error| {
            CueEngineError::configuration(format!(
                "cannot resolve unify directory {}: {error}",
                source.dir
            ))
        })?;
        if !directory.is_dir() {
            continue;
        }
        match declared_packages(&directory) {
            Some(declared) if !declared.contains(package) => continue,
            _ => {}
        }
        let argument = format!(".:{package}");
        let mut diagnostics = VecDiagnosticSink::new();
        let result = DefaultCueLoader::default()
            .load_args(PackageLoaderLoadArgsArgs {
                working_dir: &directory,
                args: &[argument.as_str()],
                options: &LoadOptions::default(),
                source_map,
                diagnostics: &mut diagnostics,
            })
            .map_err(|error| {
                CueEngineError::cue_parse(
                    &directory,
                    format!("unify directory {}: {error}", directory.display()),
                )
            })?;
        join(loaded, target, result);
    }
    Ok(())
}

/// Appends the packages of `source` to `loaded` and the files and imports of
/// its root to the package at `target`.
fn join(loaded: &mut LoadResult, target: usize, source: LoadResult) {
    let offset = loaded.packages.len();
    let Some(&source_root) = source.roots.first() else {
        return;
    };
    for (key, index) in &source.by_key {
        loaded.by_key.entry(key.clone()).or_insert(index + offset);
    }
    let root = source.packages[source_root].clone();
    loaded.packages.extend(source.packages);
    let package = &mut loaded.packages[target];
    package.files.extend(root.files);
    for key in root.package_imports {
        if !package.package_imports.contains(&key) {
            package.package_imports.push(key);
        }
    }
    for path in root.stdlib_imports {
        if !package.stdlib_imports.contains(&path) {
            package.stdlib_imports.push(path);
        }
    }
    package.resolved_import_map.extend(root.resolved_import_map);
}
