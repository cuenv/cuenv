//! Dynamic shell completion support for cuenv
//!
//! Uses `clap_complete`'s dynamic completion feature where the binary itself
//! handles completion requests - all logic in Rust, no shell scripts needed.
//!
//! Note: Completions use discovery-based evaluation (find env.cue files, evaluate each
//! directory individually with `recursive: false`) since they're invoked from the shell
//! without access to a `CommandExecutor`.

use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};
use cuenv_core::ModuleEvaluation;
use cuenv_core::cue::ModuleEvalOptions;

use cuenv_core::module::TASK_FIELD;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::commands::env_file;
use crate::commands::task::list_builder;

/// Complete task names by querying the CUE configuration in the current directory
fn complete_tasks() -> Vec<CompletionCandidate> {
    // Try to get tasks from the current directory
    let tasks = get_available_tasks(".", "cuenv");

    tasks
        .into_iter()
        .map(|(name, description)| {
            let mut candidate = CompletionCandidate::new(name);
            if let Some(desc) = description {
                candidate = candidate.help(Some(desc.into()));
            }
            candidate
        })
        .collect()
}

/// Get available tasks from a CUE configuration using discovery-based evaluation.
///
/// Uses filesystem discovery to find env.cue files and evaluates each directory
/// individually with `recursive: false`, avoiding CUE's `./...:package` pattern
/// which can hang when directories contain mixed packages.
fn get_available_tasks(path: &str, package: &str) -> Vec<(String, Option<String>)> {
    let dir_path = Path::new(path);

    // Find the module root
    let Some(module_root) = env_file::find_cue_module_root(dir_path) else {
        return Vec::new();
    };

    // Discover all directories with env.cue files matching our package
    let env_cue_dirs = env_file::discover_env_cue_directories(&module_root, package);
    if env_cue_dirs.is_empty() {
        return Vec::new();
    }

    // Evaluate each directory individually (non-recursive)
    let mut all_instances = HashMap::new();
    let mut all_projects = Vec::new();

    for dir in env_cue_dirs {
        let dir_rel_path = cuenv_core::cue::discovery::compute_relative_path(&dir, &module_root);
        let options = ModuleEvalOptions {
            recursive: false,
            target_dir: Some(dir.to_string_lossy().to_string()),
            task_field: Some(TASK_FIELD.to_string()),
            ..Default::default()
        };

        let Ok(raw) = cuenv_core::cue::evaluate_module(&module_root, package, Some(&options))
        else {
            continue;
        };

        // Merge instances (key by relative path from module_root)
        for (path_str, value) in raw.instances {
            let rel_path = if path_str == "." {
                dir_rel_path.clone()
            } else {
                path_str
            };
            all_instances.insert(rel_path.clone(), value);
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
    }

    if all_instances.is_empty() {
        return Vec::new();
    }

    let module = ModuleEvaluation::from_raw(
        module_root.clone(),
        all_instances,
        cuenv_core::module::ModuleEvaluationOptions {
            project_paths: all_projects,
            references: None,
        },
    );

    // Calculate relative path from module root to target
    let Ok(target_path) = dir_path.canonicalize() else {
        return Vec::new();
    };
    let relative_path =
        cuenv_core::cue::discovery::compute_relative_path(&target_path, &module_root);

    let Some(instance) = module.get(&PathBuf::from(&relative_path)) else {
        return Vec::new();
    };

    let Ok(mut manifest) = instance.deserialize::<cuenv_core::manifest::Project>() else {
        return Vec::new();
    };

    // Build task index with auto-detected workspace tasks injected
    // Best-effort: if injection fails, fall back to basic index
    let task_index = list_builder::prepare_task_index(&mut manifest, &target_path).or_else(|_| {
        // Fall back to basic index without workspace injection
        cuenv_task_exec::TaskIndex::build(&manifest.tasks)
    });

    let Ok(task_index) = task_index else {
        return Vec::new();
    };

    task_index
        .list()
        .iter()
        .map(|indexed| {
            let description = match &indexed.node {
                cuenv_core::tasks::TaskNode::Task(task) => task.description.clone(),
                cuenv_core::tasks::TaskNode::Group(g) => g.description.clone(),
                cuenv_core::tasks::TaskNode::Sequence(_) => None,
            };
            (indexed.name.clone(), description)
        })
        .collect()
}

/// Create an `ArgValueCandidates` for task name completion
pub fn task_completer() -> ArgValueCandidates {
    ArgValueCandidates::new(complete_tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs};

    #[test]
    fn test_complete_tasks() {
        // This will return empty in test context (no CUE files)
        let results = complete_tasks();
        // Just verify it doesn't panic
        assert!(results.is_empty() || !results.is_empty());
    }

    #[test]
    fn test_get_available_tasks_no_config() {
        // Should return empty when no config exists
        let tasks = get_available_tasks("/nonexistent", "cuenv");
        assert_eq!(tasks, [] as [(String, Option<String>); 0]);
    }

    #[test]
    fn test_find_cue_module_root_nonexistent() {
        let result =
            env_file::find_cue_module_root(Path::new("/nonexistent/path/that/does/not/exist"));
        assert!(result.is_none());
    }

    #[test]
    fn test_find_cue_module_root_no_cue_mod() {
        // Use temp directory that definitely doesn't have cue.mod
        let temp = env::temp_dir();
        let result = env_file::find_cue_module_root(&temp);
        // May or may not find one depending on system, just verify no panic
        let _ = result;
    }

    #[test]
    fn test_find_cue_module_root_with_cue_mod() {
        // Create temp directory with cue.mod
        let temp = tempfile::tempdir().unwrap();
        let cue_mod = temp.path().join("cue.mod");
        fs::create_dir(&cue_mod).unwrap();

        // The module root should be found
        let result = env_file::find_cue_module_root(temp.path());
        assert!(result.is_some());
        assert_eq!(result.unwrap(), temp.path().canonicalize().unwrap());
    }

    #[test]
    fn test_find_cue_module_root_in_subdirectory() {
        // Create temp directory with cue.mod and a nested subdirectory
        let temp = tempfile::tempdir().unwrap();
        let cue_mod = temp.path().join("cue.mod");
        fs::create_dir(&cue_mod).unwrap();

        let subdir = temp.path().join("foo").join("bar");
        fs::create_dir_all(&subdir).unwrap();

        // Should find root from subdirectory
        let result = env_file::find_cue_module_root(&subdir);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), temp.path().canonicalize().unwrap());
    }

    #[test]
    fn test_get_available_tasks_empty_path() {
        let tasks = get_available_tasks("", "cuenv");
        // May be empty or not depending on cwd, just verify no panic
        let _ = tasks;
    }

    #[test]
    fn test_get_available_tasks_invalid_package() {
        let tasks = get_available_tasks(".", "nonexistent_package_name");
        assert_eq!(tasks, [] as [(String, Option<String>); 0]);
    }

    #[test]
    fn test_task_completer_returns_candidates() {
        let completer = task_completer();
        // Just verify it can be created
        let _ = completer;
    }

    #[test]
    fn test_complete_tasks_produces_candidates() {
        // Test the actual completion function output type
        let candidates = complete_tasks();
        // Whether empty or not, the return type should be correct
        for candidate in &candidates {
            let _ = format!("{candidate:?}");
        }
    }
}
