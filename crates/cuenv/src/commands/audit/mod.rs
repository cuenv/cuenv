//! `cuenv audit`: a read-only inventory of what a project can run.
//!
//! What a project's `vars` hold and who receives them, what it can run
//! (tasks, services, hooks, secret resolvers that run a program, pinned
//! infrastructure providers), and what cuenv does by itself. Never evaluates
//! or fetches anything `cuenv sync` would otherwise be needed for; a project
//! whose imported provider types are missing or stale is reported, not
//! evaluated.

pub mod collect;
pub mod model;
mod render;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cuenv_core::Result;
use cuenv_core::lockfile::{LOCKFILE_NAME, Lockfile};
use cuenv_infrastructure::registry::ProviderSource;
use cuenv_manifest::hook::Hooks;

use crate::commands::env_file;
use crate::commands::infrastructure::types::{ImportScope, Module, import_status};
use crate::commands::module_evaluation::{PathEvaluation, evaluate_path};

use model::{AuditReport, NotEvaluated, ProjectAudit, ProviderEntry};

/// The rendered report and whether any project in scope was not evaluated,
/// so a caller can exit non-zero without parsing the report back out.
#[derive(Debug, Clone)]
pub struct AuditOutcome {
    /// The rendered text or JSON, ready to print.
    pub output: String,
    /// Whether `not_evaluated` is non-empty: a partial result should never
    /// be read as a clean one.
    pub any_not_evaluated: bool,
}

/// Options for executing the audit command.
#[derive(Clone, Copy, Debug)]
pub struct AuditOptions<'options> {
    /// None for every project the module declares, Some(path) for one.
    pub path: Option<&'options str>,
    /// CUE package name to evaluate.
    pub package: &'options str,
    /// Whether to output JSON format.
    pub json_output: bool,
}

/// Execute the audit command.
///
/// # Errors
///
/// Returns an error when `path` does not resolve to a directory inside a CUE
/// module, or when no project evaluates at all.
pub fn execute_audit(options: AuditOptions<'_>) -> Result<AuditOutcome> {
    let effective_path = options.path.unwrap_or(".");
    let start_path = Path::new(effective_path).canonicalize().map_err(|e| {
        cuenv_core::Error::io_with_path(
            "canonicalize path",
            Path::new(effective_path).to_path_buf(),
            e,
        )
    })?;
    let module_root = env_file::require_cue_module_root(&start_path)?;

    let dirs: Vec<PathBuf> = if options.path.is_some() {
        vec![start_path]
    } else {
        env_file::discover_env_cue_directories(&module_root, options.package)
    };
    if dirs.is_empty() {
        return Err(cuenv_core::Error::no_package(options.package, &module_root));
    }

    let lockfile = Lockfile::load(&module_root.join(LOCKFILE_NAME))
        .ok()
        .flatten()
        .unwrap_or_default();
    let lockfile_providers: BTreeMap<String, String> = lockfile
        .infrastructure_providers
        .iter()
        .map(|(source, locked)| (source.clone(), locked.version.clone()))
        .collect();

    let mut report = AuditReport::new();
    let module = Module {
        root: module_root.clone(),
    };
    // Resolved after the loop in one shared runtime (see below), rather than
    // one new OS thread and tokio runtime per project: a module with many
    // projects would otherwise spawn a thread per project in quick
    // succession, which is wasteful and, under heavy system load, can hit a
    // transient OS thread-creation failure.
    let mut pending_hooks: Vec<(usize, PathBuf, Option<Hooks>)> = Vec::new();

    for dir in dirs {
        let dir_rel = cuenv_core::cue::discovery::compute_relative_path(&dir, &module_root);
        let status = import_status(&module, ImportScope::Directory(&dir), &lockfile);
        if !status.is_current() {
            report.not_evaluated.push(NotEvaluated {
                path: dir_rel,
                reason: "an imported infrastructure provider's generated types are missing, \
                         unpinned or stale; run `cuenv sync`"
                    .to_string(),
                providers_needing_sync: status
                    .unpinned
                    .iter()
                    .chain(status.out_of_date.iter())
                    .map(|unpinned| provider_entry(&unpinned.source, &lockfile))
                    .collect(),
            });
            continue;
        }

        // Go through the same evaluation pipeline every other command uses:
        // it enriches `dependsOn` entries with the `_name` that `Project`
        // deserialization needs (among other enrichments), which a bare
        // `cuengine::evaluate_module` call does not add.
        let Ok(module_eval) = evaluate_path(PathEvaluation {
            target_path: &dir,
            package: options.package,
            concrete_paths: Vec::new(),
            export_paths: Vec::new(),
        }) else {
            report.not_evaluated.push(NotEvaluated {
                path: dir_rel,
                reason: "failed to evaluate".to_string(),
                providers_needing_sync: Vec::new(),
            });
            continue;
        };

        let Some(instance) = module_eval.get(Path::new(&dir_rel)) else {
            continue;
        };
        // A Base instance (no project `name`) holds config for projects
        // beneath it to inherit; it is never itself something to run.
        if instance.kind == cuenv_core::module::InstanceKind::Base {
            continue;
        }
        let Ok(project) = instance.to_project() else {
            report.not_evaluated.push(NotEvaluated {
                path: dir_rel,
                reason: "evaluated, but its shape does not match cuenv's project schema"
                    .to_string(),
                providers_needing_sync: Vec::new(),
            });
            continue;
        };

        let vars = collect::collect_vars(&project);
        let mut runnable = collect::collect_runnable(&project, &lockfile_providers);
        runnable.scripts = collect::collect_scripts(&dir, &instance.value);
        let automatic = collect::collect_automatic(&project, &instance.value);
        let not_modeled = collect::not_modeled(&project);

        report.evaluated.push(ProjectAudit {
            path: dir_rel,
            name: project.name.clone(),
            vars,
            runnable,
            automatic,
            not_modeled,
        });
        let index = report.evaluated.len() - 1;
        pending_hooks.push((index, dir, project.hooks.clone()));
    }

    if !pending_hooks.is_empty() {
        let approvals = super::autosync::block_on(async {
            let mut results = Vec::with_capacity(pending_hooks.len());
            for (_, dir, hooks) in &pending_hooks {
                results.push(collect::hooks_approved(dir, hooks.as_ref()).await);
            }
            results
        })?;
        for ((index, _, _), approved) in pending_hooks.into_iter().zip(approvals) {
            report.evaluated[index].runnable.hooks_approved = approved?;
        }
    }

    let any_not_evaluated = !report.not_evaluated.is_empty();
    let output = if options.json_output {
        serde_json::to_string_pretty(&report).map_err(|e| {
            cuenv_core::Error::configuration(format!("Failed to serialize JSON: {e}"))
        })?
    } else {
        render::render_text(&report)
    };
    Ok(AuditOutcome {
        output,
        any_not_evaluated,
    })
}

fn provider_entry(source: &ProviderSource, lockfile: &Lockfile) -> ProviderEntry {
    let version = lockfile
        .infrastructure_providers
        .get(&source.to_string())
        .map_or_else(|| "(unpinned)".to_string(), |locked| locked.version.clone());
    ProviderEntry {
        source: source.to_string(),
        version,
    }
}

#[cfg(test)]
mod boundary_tests {
    //! `cuenv audit` only reads: it must never depend on the crates that
    //! execute processes or services, or spawn one itself. A grep over its
    //! own source enforces that boundary more cheaply than a cross-crate
    //! dependency graph check would.

    /// Built by concatenation so this list is never itself a match for the
    /// scan it drives.
    fn forbidden() -> Vec<String> {
        vec![
            format!("cuenv{}secrets", "_"),
            format!("cuenv{}task{}exec", "_", "_"),
            format!("cuenv{}services", "_"),
            format!("std::process::{}", "Command"),
            format!("tokio::{}", "process"),
        ]
    }

    #[test]
    fn audit_never_references_an_executing_crate_or_api() {
        let forbidden = forbidden();
        for file in ["mod.rs", "collect.rs", "render.rs", "model.rs"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/commands/audit")
                .join(file);
            let source = std::fs::read_to_string(&path).unwrap_or_else(|error| {
                panic!("reading {}: {error}", path.display());
            });
            // Only the production code above this module's own test code,
            // whose fixtures are free to name whatever they like.
            let production = source.split("#[cfg(test)]").next().unwrap_or(&source);
            for term in &forbidden {
                assert!(
                    !production.contains(term.as_str()),
                    "{} must not reference {term}: cuenv audit only reads",
                    path.display()
                );
            }
        }
    }
}
