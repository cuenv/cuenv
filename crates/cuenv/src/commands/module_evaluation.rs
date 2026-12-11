use super::{CommandExecutor, convert_engine_error, env_file, schema_compat};
use cuenv_ci::discovery::EvaluationMetadataBuilder;
use cuenv_core::cue::{InstanceFailures, InstanceText, ModuleEvalOptions};

use cuenv_core::module::TASK_FIELD;
use cuenv_core::{ModuleEvaluation, ModuleEvaluationInput, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;

/// A path-local evaluation of the instance in one directory.
pub(super) struct PathEvaluation<'request> {
    /// Canonical directory of the instance.
    pub(super) target_path: &'request Path,
    /// CUE package to evaluate.
    pub(super) package: &'request str,
    /// Top-level fields that must evaluate to concrete values. Ordinary
    /// commands name none; a command whose fields drive external side
    /// effects names them, so an undefined reference or a missing required
    /// argument there fails evaluation instead of becoming null.
    pub(super) concrete_paths: Vec<String>,
    /// Export only these paths after building the CUE instance.
    pub(super) export_paths: Vec<String>,
}

/// Evaluate the instance in one directory of its CUE module.
///
/// # Errors
///
/// Returns an error when no CUE module contains the directory, evaluation
/// fails, or the directory has no instance of the package.
pub(super) fn evaluate_path(request: PathEvaluation<'_>) -> Result<ModuleEvaluation> {
    evaluate_path_as(request, InstanceText::Parsed).map(|exact| exact.module)
}

/// An evaluation of one directory, with the JSON text of each instance.
pub(super) struct ExactModuleEvaluation {
    /// The evaluation.
    pub(super) module: ModuleEvaluation,
    /// The exported JSON of each instance exactly as CUE wrote it, keyed by
    /// path relative to the module root like the instances. Numbers in it
    /// are exact, where the parsed instances round a decimal that does not
    /// fit an `f64`.
    pub(super) text: HashMap<String, String>,
}

/// [`evaluate_path`], keeping the exported text of each instance.
///
/// # Errors
///
/// As [`evaluate_path`].
pub(super) fn evaluate_path_exactly(request: PathEvaluation<'_>) -> Result<ExactModuleEvaluation> {
    evaluate_path_as(request, InstanceText::Kept)
}

fn evaluate_path_as(
    request: PathEvaluation<'_>,
    instance_text: InstanceText,
) -> Result<ExactModuleEvaluation> {
    let PathEvaluation {
        target_path,
        package,
        concrete_paths,
        export_paths,
    } = request;
    let module_root = env_file::find_cue_module_root(target_path).ok_or_else(|| {
        cuenv_core::Error::configuration(format!(
            "No CUE module found (looking for cue.mod/) starting from: {}",
            target_path.display()
        ))
    })?;
    schema_compat::warn_for_module(&module_root)?;

    let target_rel_path =
        cuenv_core::cue::discovery::compute_relative_path(target_path, &module_root);
    let options = ModuleEvalOptions {
        recursive: false,
        with_meta: true,
        with_references: true,
        target_dir: Some(target_path.to_string_lossy().to_string()),
        concrete_paths,
        export_paths,
        task_field: Some(TASK_FIELD.to_string()),
        instance_text,
        ..Default::default()
    };

    let raw = cuenv_core::cue::evaluate_module(&module_root, package, Some(&options))
        .map_err(convert_engine_error)?;

    // The engine deliberately represents an absent package as an empty
    // successful result so presentation-only integrations (such as
    // Cuetty) can distinguish absence from a malformed CUE file. The
    // cuenv CLI, however, requires its selected package to exist before
    // any command can operate on the module.
    if raw.instances.is_empty() {
        return Err(cuenv_core::Error::configuration(format!(
            "No env.cue files declaring package '{package}' found in module: {}",
            module_root.display(),
        )));
    }

    let mut instances = HashMap::new();
    let mut projects = Vec::new();
    let mut metadata = EvaluationMetadataBuilder::default();
    let text = raw
        .instance_text
        .into_iter()
        .map(|(path, text)| {
            if path == "." {
                (target_rel_path.clone(), text)
            } else {
                (path, text)
            }
        })
        .collect();

    for (path_str, value) in raw.instances {
        let rel_path = if path_str == "." {
            target_rel_path.clone()
        } else {
            path_str
        };
        instances.insert(rel_path, value);
    }

    for project_path in raw.projects {
        let rel_project_path = if project_path == "." {
            target_rel_path.clone()
        } else {
            project_path
        };
        if !projects.contains(&rel_project_path) {
            projects.push(rel_project_path);
        }
    }

    for (meta_key, meta_value) in raw.meta {
        let adjusted_key =
            cuenv_core::cue::discovery::adjust_meta_key_path(&meta_key, &target_rel_path);
        metadata.insert(adjusted_key, meta_value);
    }

    Ok(ExactModuleEvaluation {
        module: ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: module_root,
            raw_instances: instances,
            project_paths: projects,
            metadata: metadata.finish(),
        }),
        text,
    })
}

impl CommandExecutor {
    pub(super) fn evaluate_path_module(&self, target_path: &Path) -> Result<ModuleEvaluation> {
        evaluate_path(PathEvaluation {
            target_path,
            package: &self.package,
            concrete_paths: Vec::new(),
            export_paths: Vec::new(),
        })
    }

    pub(super) fn evaluate_workspace_module(&self, module_root: &Path) -> Result<ModuleEvaluation> {
        // Fast path: evaluate the entire module in a single recursive CUE
        // evaluation (equivalent to `cue eval ./...`). This loads the module
        // and compiles imported schema packages once instead of once per
        // directory, which is significantly faster for monorepos.
        match self.evaluate_workspace_module_recursive(module_root) {
            Ok(module) => Ok(module),
            Err(e) => {
                tracing::warn!(
                    module_root = %module_root.display(),
                    error = %e,
                    "Recursive workspace evaluation failed - falling back to per-directory evaluation"
                );
                self.evaluate_workspace_module_fan_out(module_root)
            }
        }
    }

    /// Evaluate the whole workspace with one recursive CUE evaluation.
    ///
    /// The Go bridge loads the module once and builds every package instance
    /// in a shared CUE context, skipping directories whose package does not
    /// match. An instance that fails to build fails the evaluation: a
    /// project left out could not be checked for a duplicate name.
    fn evaluate_workspace_module_recursive(&self, module_root: &Path) -> Result<ModuleEvaluation> {
        let options = ModuleEvalOptions {
            recursive: true,
            exclude_directories: gitignored_directories(module_root),
            with_meta: true,
            with_references: true,
            task_field: Some(TASK_FIELD.to_string()),
            instance_failures: InstanceFailures::Fail,
            ..Default::default()
        };

        tracing::info!("evaluate_workspace_module single recursive evaluation");
        let raw = cuenv_core::cue::evaluate_module(module_root, &self.package, Some(&options))
            .map_err(convert_engine_error)?;

        // Keep the CLI contract consistent with path-local evaluation: an
        // explicitly selected package must have at least one instance. The
        // engine's empty-success result is reserved for integrations that use
        // package presence as an optional lookup.
        if raw.instances.is_empty() {
            return Err(cuenv_core::Error::configuration(format!(
                "No env.cue files declaring package '{}' found in module: {}",
                self.package,
                module_root.display(),
            )));
        }

        let mut metadata = EvaluationMetadataBuilder::default();
        for (meta_key, meta_value) in raw.meta {
            metadata.insert(meta_key, meta_value);
        }

        Ok(ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: module_root.to_path_buf(),
            raw_instances: raw.instances,
            project_paths: raw.projects,
            metadata: metadata.finish(),
        }))
    }

    fn evaluate_workspace_module_fan_out(&self, module_root: &Path) -> Result<ModuleEvaluation> {
        let env_cue_dirs =
            cuenv_core::cue::discovery::discover_env_cue_directories(module_root, &self.package);

        if env_cue_dirs.is_empty() {
            return Err(cuenv_core::Error::configuration(format!(
                "No env.cue files declaring package '{}' found in module: {}",
                self.package,
                module_root.display(),
            )));
        }

        let package = &self.package;
        tracing::info!(
            env_cue_dirs = env_cue_dirs.len(),
            rayon_threads = rayon::current_num_threads(),
            "evaluate_workspace_module fan-out"
        );
        let results: Vec<_> = env_cue_dirs
            .par_iter()
            .map(|dir| {
                tracing::debug!(dir = %dir.display(), "cuenv_core::cue::evaluate_module begin");
                let options = ModuleEvalOptions {
                    recursive: false,
                    with_meta: true,
                    with_references: true,
                    target_dir: Some(dir.to_string_lossy().to_string()),
                    task_field: Some(TASK_FIELD.to_string()),
                    ..Default::default()
                };
                let dir_rel_path =
                    cuenv_core::cue::discovery::compute_relative_path(dir, module_root);

                match cuenv_core::cue::evaluate_module(module_root, package, Some(&options)) {
                    Ok(raw) => Ok((dir_rel_path, raw)),
                    Err(e) => {
                        tracing::warn!(
                            dir = %dir.display(),
                            error = %e,
                            "Failed to evaluate env.cue - skipping directory"
                        );
                        Err((dir.clone(), e))
                    }
                }
            })
            .collect();

        let mut all_instances = HashMap::new();
        let mut all_projects = Vec::new();
        let mut metadata = EvaluationMetadataBuilder::default();
        let mut eval_errors = Vec::new();

        for result in results {
            match result {
                Ok((dir_rel_path, raw)) => {
                    for (path_str, value) in raw.instances {
                        let rel_path = if path_str == "." {
                            dir_rel_path.clone()
                        } else {
                            path_str
                        };
                        all_instances.insert(rel_path, value);
                    }

                    for project_path in raw.projects {
                        let rel_project_path = if project_path == "." {
                            dir_rel_path.clone()
                        } else {
                            project_path
                        };
                        if !all_projects.contains(&rel_project_path) {
                            all_projects.push(rel_project_path);
                        }
                    }

                    for (meta_key, meta_value) in raw.meta {
                        let adjusted_key = cuenv_core::cue::discovery::adjust_meta_key_path(
                            &meta_key,
                            &dir_rel_path,
                        );
                        metadata.insert(adjusted_key, meta_value);
                    }
                }
                Err((dir, e)) => eval_errors.push((dir, e)),
            }
        }

        if all_instances.is_empty() {
            let error_summary = cuenv_core::cue::discovery::format_eval_errors(&eval_errors);
            return Err(cuenv_core::Error::configuration(format!(
                "No instances could be evaluated. All directories failed:\n{error_summary}"
            )));
        }
        // Fail closed: a directory that does not evaluate could declare a
        // project with a name another project uses.
        if !eval_errors.is_empty() {
            let error_summary = cuenv_core::cue::discovery::format_eval_errors(&eval_errors);
            return Err(cuenv_core::Error::configuration(format!(
                "cannot confirm that project names are unique in this module; these \
                 directories fail to evaluate:\n{error_summary}"
            )));
        }

        Ok(ModuleEvaluation::from_raw_parts(ModuleEvaluationInput {
            root: module_root.to_path_buf(),
            raw_instances: all_instances,
            project_paths: all_projects,
            metadata: metadata.finish(),
        }))
    }
}

/// The directories below `module_root` that git ignores, as module-relative
/// `/`-separated paths, for a recursive evaluation to leave out: build output
/// and scratch trees are not part of the module, as they are not part of a
/// task's inputs.
///
/// A repository whose ignore rules cannot be read evaluates every directory.
pub(super) fn gitignored_directories(module_root: &Path) -> Vec<String> {
    cuenv_vcs::ignored_directories(module_root).map_or_else(
        |error| {
            tracing::warn!(
                module_root = %module_root.display(),
                %error,
                "Could not read the repository's ignore rules; evaluating every directory"
            );
            Vec::new()
        },
        |directories| {
            directories
                .iter()
                .map(|directory| {
                    directory
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .collect()
        },
    )
}
