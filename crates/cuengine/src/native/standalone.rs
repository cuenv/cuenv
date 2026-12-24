//! Evaluation of one file, and the reading of a module file.

use std::path::Path;

use rscue_core::{InMemorySourceMap, Severity, VecDiagnosticSink};
use rscue_evaluator::{CueEvaluator, EvalOptions};
use rscue_loader::{
    CueModFileParser, DefaultCueLoader, LoadOptions, ModFileParser, PackageLoader,
    PackageLoaderLoadFilesArgs,
};

use super::export::export_lenient;
use super::render::{concreteness_errors, hard_errors, render_errors};
use crate::error::{CueEngineError, Result};
use crate::module::{ModuleDeclaration, ModuleDependencyVersion};

/// Evaluates one explicitly named file in its original module. Unlike a
/// directory query this does not unify neighbouring package files.
pub fn evaluate_cue_file(file_path: &Path) -> Result<serde_json::Value> {
    if file_path.as_os_str().is_empty() {
        return Err(CueEngineError::configuration(
            "CUE file path cannot be empty",
        ));
    }
    let file = std::path::absolute(file_path).map_err(|error| {
        CueEngineError::configuration(format!("Cannot resolve CUE file path: {error}"))
    })?;
    let directory = file.parent().unwrap_or(&file).to_path_buf();

    let mut sources = InMemorySourceMap::new();
    let mut diagnostics = VecDiagnosticSink::new();
    let files = [file.as_path()];
    let loaded = DefaultCueLoader::default()
        .load_files(PackageLoaderLoadFilesArgs {
            working_dir: &directory,
            files: &files,
            options: &LoadOptions::default(),
            source_map: &mut sources,
            diagnostics: &mut diagnostics,
        })
        .map_err(|error| CueEngineError::cue_parse(&file, error.to_string()))?;
    let output = CueEvaluator::new()
        .eval_loaded(&loaded, sources, &EvalOptions::default())
        .map_err(|error| CueEngineError::cue_parse(&file, error.to_string()))?;
    let Some((_, value)) = output.roots.first() else {
        return Err(CueEngineError::cue_parse(
            &file,
            format!("Expected one CUE instance for {}, got 0", file.display()),
        ));
    };

    let mut errors: Vec<_> = output
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| super::render::ValueError {
            path: String::new(),
            message: diagnostic.message.clone(),
            span: diagnostic.span,
        })
        .collect();
    if errors.is_empty() {
        errors = hard_errors(value);
    }
    if errors.is_empty() {
        errors = concreteness_errors(value, "");
    }
    if !errors.is_empty() {
        return Err(CueEngineError::cue_parse(
            &file,
            render_errors(&errors, &output.source_map, &directory),
        ));
    }
    let text = export_lenient(value)
        .map_err(|error| CueEngineError::cue_parse(&file, error.to_string()))?;
    serde_json::from_str(&text).map_err(|error| {
        CueEngineError::cue_parse(
            &file,
            format!("the exported file is not valid JSON: {error}"),
        )
    })
}

/// Reads and parses `cue.mod/module.cue` with the module file parser.
fn read_module_file(module_root: &Path) -> Result<rscue_loader::ModuleFile> {
    if module_root.as_os_str().is_empty() {
        return Err(CueEngineError::configuration(
            "module root path cannot be empty",
        ));
    }
    let module_file = module_root.join("cue.mod").join("module.cue");
    let hint = "Ensure path contains a valid cue.mod/module.cue file";
    let source = std::fs::read_to_string(&module_file).map_err(|error| {
        CueEngineError::configuration(format!(
            "Failed to parse {}: failed to read {}: {error}. {hint}",
            module_file.display(),
            module_file.display()
        ))
    })?;
    CueModFileParser
        .parse_non_strict(&module_file, &source)
        .map_err(|error| {
            CueEngineError::configuration(format!(
                "Failed to parse {}: {error}. {hint}",
                module_file.display()
            ))
        })
}

/// Reads the module path declared by `cue.mod/module.cue`, as the evaluator
/// reads it: the path as written (with its `@vN` suffix, if any), not the first
/// line that happens to start with `module:`.
pub fn module_declaration(module_root: &Path) -> Result<ModuleDeclaration> {
    let parsed = read_module_file(module_root)?;
    if parsed.module.is_empty() {
        return Err(CueEngineError::configuration(format!(
            "{} does not declare a `module:` path",
            module_root.join("cue.mod").join("module.cue").display()
        )));
    }
    Ok(ModuleDeclaration {
        path: parsed.module,
        base: parsed.base_module,
    })
}

/// Reads the version of a dependency from `cue.mod/module.cue`.
pub fn module_dependency_version(
    module_root: &Path,
    dependency_path: &str,
) -> Result<ModuleDependencyVersion> {
    let parsed = read_module_file(module_root)?;
    // The major an unqualified import selects, as the loader resolves it: the
    // only one declared, or the one marked `default`. Two majors with no
    // default are ambiguous; evaluating the module reports that, so no single
    // version is named here.
    let version = parsed
        .resolve_dep(dependency_path, None)
        .ok()
        .flatten()
        .map(|resolved| resolved.version)
        .filter(|version| !version.is_empty());
    Ok(ModuleDependencyVersion { version })
}
