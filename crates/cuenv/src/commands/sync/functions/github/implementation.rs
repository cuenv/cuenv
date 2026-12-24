//! Generate GitHub workflows for discovered projects.

use super::super::CiSyncOptions;
use super::super::implementation::ProjectInfo;
use super::batch::{self, ResolvedBatch};
use super::{infrastructure, matrix};
use cuenv_core::Result;
use cuenv_github::GitHubConfigExt;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::instrument;

pub(in crate::commands::sync::functions) struct GithubSyncRequest<'request> {
    pub(in crate::commands::sync::functions) repo_root: &'request Path,
    pub(in crate::commands::sync::functions) options: CiSyncOptions<'request>,
    pub(in crate::commands::sync::functions) projects: &'request [ProjectInfo],
    /// The module's other projects, which no workflow is generated for but a
    /// dependency on one of their tasks is followed into.
    pub(in crate::commands::sync::functions) other_projects: &'request [ProjectInfo],
    /// CUE package the projects were evaluated from.
    pub(in crate::commands::sync::functions) package: &'request str,
}

#[derive(Clone, Copy)]
struct GithubWorkflowFilesSyncRequest<'request> {
    workflows_dir: &'request Path,
    workflows: &'request [(String, String)],
    stale_workflows: &'request [&'request str],
    options: CiSyncOptions<'request>,
}

/// Sync GitHub Actions workflow files from CUE configuration.
#[instrument(name = "sync_github", skip_all)]
pub(in crate::commands::sync::functions) async fn execute_sync_github(
    request: GithubSyncRequest<'_>,
) -> Result<String> {
    let GithubSyncRequest {
        repo_root,
        options,
        projects,
        other_projects,
        package,
    } = request;
    if projects.is_empty() {
        return Err(cuenv_core::Error::configuration(
            "No cuenv projects found. Ensure env.cue files declare 'package cuenv'",
        ));
    }

    let Generated {
        workflows: all_workflows,
        stale: stale_workflows,
    } = generate_workflows(&WorkflowsRequest {
        projects,
        other_projects,
        package,
    })?;
    let stale_workflows: Vec<&str> = stale_workflows.iter().map(String::as_str).collect();

    let workflows_dir = repo_root.join(".github/workflows");
    sync_github_workflow_files(GithubWorkflowFilesSyncRequest {
        workflows_dir: &workflows_dir,
        workflows: &all_workflows,
        stale_workflows: &stale_workflows,
        options,
    })
}

/// What a sync reads to decide which workflows exist.
pub(in crate::commands::sync::functions) struct WorkflowsRequest<'request> {
    pub(in crate::commands::sync::functions) projects: &'request [ProjectInfo],
    pub(in crate::commands::sync::functions) other_projects: &'request [ProjectInfo],
    pub(in crate::commands::sync::functions) package: &'request str,
}

/// The workflow files the projects generate, and those that are stale.
pub(in crate::commands::sync::functions) struct Generated {
    pub(in crate::commands::sync::functions) workflows: Vec<(String, String)>,
    pub(in crate::commands::sync::functions) stale: Vec<String>,
}

/// Generates every GitHub workflow of `projects`, per project and pipeline.
pub(in crate::commands::sync::functions) fn generate_workflows(
    request: &WorkflowsRequest<'_>,
) -> Result<Generated> {
    let WorkflowsRequest {
        projects,
        other_projects,
        package,
    } = *request;
    // Each project with CI config gets its own workflow files
    let mut all_workflows: Vec<(String, String)> = Vec::new();
    let mut hestia_enabled = false;
    let module_projects: Arc<BTreeMap<PathBuf, cuenv_core::manifest::Project>> = Arc::new(
        projects
            .iter()
            .chain(other_projects)
            .map(|project| {
                (
                    module_relative(&project.relative_path),
                    project.config.clone(),
                )
            })
            .collect(),
    );
    for project in projects {
        let Some(ci) = &project.config.ci else {
            continue;
        };
        for (pipeline_name, pipeline) in &ci.pipelines {
            // Per-pipeline `providers` replaces the global list, so a pipeline
            // for another provider gets no GitHub workflow.
            if !ci
                .providers_for_pipeline(pipeline_name)
                .iter()
                .any(|provider| provider == "github")
            {
                continue;
            }
            let github_config = ci.github_config_for_pipeline(pipeline_name)?;
            hestia_enabled |= github_config.hestia.is_some();
            validate_workflow_file(pipeline_name, github_config.file.as_deref())?;
            let workflows = generate_github_workflow_for_project(WorkflowRequest {
                project,
                pipeline_name,
                pipeline,
                module_projects: &module_projects,
            })?;
            all_workflows.extend(workflows);
        }
    }
    let mut stale_workflows: Vec<String> = Vec::new();
    for project in projects {
        all_workflows.extend(infrastructure::generate_workflows(project, package)?);
        stale_workflows.extend(infrastructure::stale_workflows(project, package)?);
    }

    // The cache GC workflow is one file for the whole repository, so a project
    // that does not use Hestia must not remove it while another project does.
    hestia_enabled |= other_projects.iter().any(uses_hestia);

    if hestia_enabled {
        let workflow = cuenv_github::workflow::build_hestia_gc_workflow();
        let yaml = workflow.to_yaml().map_err(|error| {
            cuenv_core::Error::configuration(format!(
                "Failed to serialize Hestia cache GC workflow: {error}"
            ))
        })?;
        all_workflows.push((
            cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME.to_string(),
            yaml,
        ));
    }

    if !hestia_enabled {
        stale_workflows.push(cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME.to_string());
    }
    reject_duplicate_workflow_files(&all_workflows)?;
    Ok(Generated {
        workflows: all_workflows,
        stale: stale_workflows,
    })
}

/// Whether a project of the module may use Hestia cache GC in a GitHub
/// pipeline. A project whose GitHub configuration cannot be decoded counts as
/// a user: the sync of that project reports the error, and the shared workflow
/// must not disappear because of it.
fn uses_hestia(project: &ProjectInfo) -> bool {
    let Some(ci) = &project.config.ci else {
        return false;
    };
    ci.pipelines.keys().any(|pipeline_name| {
        ci.providers_for_pipeline(pipeline_name)
            .iter()
            .any(|provider| provider == "github")
            && ci
                .github_config_for_pipeline(pipeline_name)
                .map_or(true, |config| config.hestia.is_some())
    })
}

/// Whether a scoped sync must read the rest of the module to decide about
/// workflows several projects share.
///
/// The Hestia cache GC workflow is one file for the repository. A scoped sync
/// of a project that does not use Hestia would remove it, so while the file
/// exists the other projects are read first; nothing else is read when the
/// file is absent or the project itself uses Hestia.
pub(in crate::commands::sync::functions) fn shared_workflow_needs_module(
    repo_root: &Path,
    projects: &[ProjectInfo],
) -> bool {
    !projects.iter().any(uses_hestia)
        && repo_root
            .join(".github/workflows")
            .join(cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME)
            .exists()
}

/// Workflow files cuenv wrote that no pipeline generates any more, such as
/// the file of a pipeline that was renamed or removed. A file counts only
/// when it starts with the header cuenv writes, so one a person wrote is
/// never named. Nothing is deleted.
///
/// `request` must cover every project of the module: a workflow of a project
/// left out would look like a leftover.
pub(in crate::commands::sync::functions) fn leftover_workflows(
    repo_root: &Path,
    request: &WorkflowsRequest<'_>,
) -> Result<Vec<String>> {
    let Generated { workflows, stale } = generate_workflows(request)?;
    let known: HashSet<&str> = workflows
        .iter()
        .map(|(filename, _)| filename.as_str())
        .chain(stale.iter().map(String::as_str))
        .collect();
    let workflows_dir = repo_root.join(".github/workflows");
    let Ok(entries) = std::fs::read_dir(&workflows_dir) else {
        return Ok(Vec::new());
    };
    let mut leftovers = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            cuenv_core::Error::io_with_path(
                "read workflows directory",
                workflows_dir.clone(),
                error,
            )
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_workflow = Path::new(&name)
            .extension()
            .is_some_and(|extension| extension == "yml" || extension == "yaml");
        if !is_workflow || known.contains(name.as_str()) {
            continue;
        }
        // A file that cannot be read as text was not written by cuenv.
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        if content.starts_with(cuenv_github::workflow::GENERATED_HEADER) {
            leftovers.push(name);
        }
    }
    leftovers.sort();
    Ok(leftovers)
}

/// A configured workflow file is a stem or a `.yml` name: no path, no other characters.
fn validate_workflow_file(pipeline_name: &str, file: Option<&str>) -> Result<()> {
    let Some(file) = file else {
        return Ok(());
    };
    let stem = file.strip_suffix(".yml").unwrap_or(file);
    let valid = !stem.is_empty()
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(cuenv_core::Error::configuration(format!(
            "Pipeline '{pipeline_name}' sets github file '{file}', which must be a file name of \
             letters, digits, '-' and '_' (with an optional .yml), not a path"
        )))
    }
}

/// Two workflows written to one file would silently overwrite each other.
fn reject_duplicate_workflow_files(workflows: &[(String, String)]) -> Result<()> {
    let mut seen = HashSet::new();
    match workflows
        .iter()
        .find(|(filename, _)| !seen.insert(filename.as_str()))
    {
        Some((filename, _)) => Err(cuenv_core::Error::configuration(format!(
            "More than one workflow is written to .github/workflows/{filename}. \
             Give each pipeline its own github.file."
        ))),
        None => Ok(()),
    }
}

/// A project's directory relative to the module root as the binding of
/// project names spells it: empty for the root.
fn module_relative(relative_path: &Path) -> PathBuf {
    relative_path
        .components()
        .filter(|component| !matches!(component, std::path::Component::CurDir))
        .collect()
}

fn sync_github_workflow_files(request: GithubWorkflowFilesSyncRequest<'_>) -> Result<String> {
    let GithubWorkflowFilesSyncRequest {
        workflows_dir,
        workflows,
        stale_workflows,
        options,
    } = request;
    let mut output_lines = Vec::new();

    // Check mode: compare generated content with existing files
    if options.check {
        let mut out_of_sync = Vec::new();
        for (filename, content) in workflows {
            let path = workflows_dir.join(filename);
            if path.exists() {
                let existing = std::fs::read_to_string(&path).map_err(|e| {
                    cuenv_core::Error::io_with_path("read workflow file", path.clone(), e)
                })?;
                if existing != *content {
                    out_of_sync.push(filename.clone());
                }
            } else {
                out_of_sync.push(format!("{filename} (missing)"));
            }
        }
        for filename in stale_workflows {
            if workflows_dir.join(filename).exists() {
                out_of_sync.push(format!("{filename} (stale)"));
            }
        }
        if !out_of_sync.is_empty() {
            return Err(cuenv_core::Error::configuration(format!(
                "GitHub workflows out of sync: {}. Run 'cuenv sync ci' to update.",
                out_of_sync.join(", ")
            )));
        }
        return if workflows.is_empty() {
            Ok(String::new())
        } else {
            Ok(format!("GitHub: {} workflow(s) in sync", workflows.len()))
        };
    }

    // Dry-run or normal mode
    for (filename, content) in workflows {
        let workflow_path = workflows_dir.join(filename);
        let exists = workflow_path.exists();

        // Check if content matches (skip if unchanged)
        if exists && !options.dry_run.is_dry_run() {
            let existing = std::fs::read_to_string(&workflow_path).unwrap_or_default();
            if existing == *content {
                output_lines.push(format!("GitHub: {filename} (unchanged)"));
                continue;
            }
        }

        if options.dry_run.is_dry_run() {
            if exists {
                output_lines.push(format!("GitHub: Would update {filename}"));
            } else {
                output_lines.push(format!("GitHub: Would create {filename}"));
            }
        } else {
            // Create directory if needed
            if !workflows_dir.exists() {
                std::fs::create_dir_all(workflows_dir).map_err(|e| {
                    cuenv_core::Error::io_with_path(
                        "create directory",
                        workflows_dir.to_path_buf(),
                        e,
                    )
                })?;
            }

            std::fs::write(&workflow_path, content).map_err(|e| {
                cuenv_core::Error::io_with_path("write workflow file", workflow_path.clone(), e)
            })?;

            if exists {
                output_lines.push(format!("GitHub: Updated {filename}"));
            } else {
                output_lines.push(format!("GitHub: Created {filename}"));
            }
        }
    }

    for filename in stale_workflows {
        let workflow_path = workflows_dir.join(filename);
        if !workflow_path.exists() {
            continue;
        }

        if options.dry_run.is_dry_run() {
            output_lines.push(format!("GitHub: Would remove {filename}"));
            continue;
        }

        std::fs::remove_file(&workflow_path).map_err(|error| {
            cuenv_core::Error::io_with_path(
                "remove stale workflow file",
                workflow_path.clone(),
                error,
            )
        })?;
        output_lines.push(format!("GitHub: Removed {filename}"));
    }

    Ok(output_lines.join("\n"))
}

/// Collected pipeline context from project discovery.
pub(super) struct PipelineContext {
    pub(super) is_release: bool,
    pub(super) cuenv_source: cuenv_manifest::config::CuenvSource,
    /// Pipeline generation mode (thin vs expanded)
    pub(super) mode: cuenv_core::ci::PipelineMode,
    pub(super) github_config: cuenv_github::config::GitHubConfig,
    pub(super) trigger: cuenv_ci::ir::TriggerCondition,
    pub(super) concurrency: Option<cuenv_core::ci::PipelineConcurrency>,
    pub(super) gate: Option<cuenv_core::ci::PipelineGate>,
    pub(super) changes: Option<cuenv_core::ci::PipelineChanges>,
    pub(super) project_name: Option<String>,
    /// Relative path to project directory (for working-directory in monorepos)
    pub(super) project_path: Option<String>,
    pub(super) environment: Option<String>,
    pub(super) runtimes: Vec<cuenv_ci::ir::Runtime>,
    /// All tasks including phase tasks (phase tasks have phase field set)
    pub(super) tasks: Vec<cuenv_ci::ir::Task>,
    /// Original pipeline tasks (with matrix/artifacts/params info), each job
    /// replaced by the tasks it runs
    pub(super) pipeline_tasks: Vec<cuenv_core::ci::PipelineTask>,
    /// The pipeline's jobs: tasks that share one job of the workflow
    pub(super) batches: Vec<ResolvedBatch>,
    /// Optional project remote cache config with CI trust-boundary settings
    pub(super) remote_cache: Option<cuenv_core::manifest::RemoteCache>,
}

impl PipelineContext {
    /// Build an IntermediateRepresentation from this context.
    pub(super) fn to_ir(&self, pipeline_name: &str) -> cuenv_ci::ir::IntermediateRepresentation {
        cuenv_ci::ir::IntermediateRepresentation {
            version: "1.5".to_string(),
            pipeline: cuenv_ci::ir::PipelineMetadata {
                name: pipeline_name.to_string(),
                mode: self.mode,
                environment: self.environment.clone(),
                requires_onepassword: false,
                project_name: self.project_name.clone(),
                project_path: self.project_path.clone(),
                trigger: Some(self.trigger.clone()),
                concurrency: self.concurrency.clone(),
                gate: self.gate.clone(),
                changes: self.changes.clone(),
                pipeline_tasks: self
                    .pipeline_tasks
                    .iter()
                    .map(|t| t.task_name().to_string())
                    .collect(),
                pipeline_task_defs: self.pipeline_tasks.clone(),
            },
            runtimes: self.runtimes.clone(),
            tasks: self.tasks.clone(),
        }
    }

    /// Build the emitter used for each of the pipeline's workflow modes.
    pub(super) fn github_emitter(&self) -> cuenv_github::workflow::GitHubActionsEmitter {
        let emitter =
            cuenv_github::workflow::GitHubActionsEmitter::from_config(&self.github_config)
                .with_nix();
        match &self.remote_cache {
            Some(remote) => emitter.with_remote_cache(remote.clone()),
            None => emitter,
        }
    }

    /// The job that runs the task, when it is a member of one.
    pub(super) fn batch_of(&self, task_id: &str) -> Option<&ResolvedBatch> {
        self.batches
            .iter()
            .find(|batch| batch.members.iter().any(|member| member.id == task_id))
    }

    /// Get regular (non-phase) tasks from this context.
    pub(super) fn regular_tasks(&self) -> Vec<&cuenv_ci::ir::Task> {
        self.tasks.iter().filter(|t| t.phase.is_none()).collect()
    }
}

/// Check if any pipeline tasks have matrix configurations that require expansion.
///
/// Returns true only for tasks with actual matrix dimensions (non-empty matrix map).
/// Aggregation tasks (empty matrix with artifacts) return false.
pub(in crate::commands::sync::functions) fn has_matrix_tasks(
    pipeline_tasks: &[cuenv_core::ci::PipelineTask],
) -> bool {
    pipeline_tasks
        .iter()
        .any(cuenv_core::ci::PipelineTask::has_matrix_dimensions)
}

/// One pipeline of one project to generate workflows for.
#[derive(Clone, Copy)]
struct WorkflowRequest<'request> {
    project: &'request ProjectInfo,
    pipeline_name: &'request str,
    pipeline: &'request cuenv_core::ci::Pipeline,
    /// Every project of the module by its directory relative to the module
    /// root, which a dependency on another project's task is followed into.
    module_projects: &'request Arc<BTreeMap<PathBuf, cuenv_core::manifest::Project>>,
}

/// Generate GitHub workflow files for a single project and pipeline.
fn generate_github_workflow_for_project(
    request: WorkflowRequest<'_>,
) -> Result<Vec<(String, String)>> {
    use cuenv_core::ci::PipelineMode;

    let pipeline_name = request.pipeline_name;
    let ctx = build_project_pipeline_context(request)?;

    // Dispatch based on pipeline mode
    // Note: Matrix tasks ALWAYS require multi-job workflow regardless of mode,
    // since they need to run on different runners for each matrix dimension.
    match ctx.mode {
        PipelineMode::Thin => {
            // Thin mode with matrix tasks still needs multi-job workflow
            if has_matrix_tasks(&ctx.pipeline_tasks) {
                reject_job_if(pipeline_name, &ctx)?;
                reject_external_dependencies(pipeline_name, &ctx)?;
                reject_cleanups(pipeline_name, &ctx)?;
                matrix::emit_matrix_workflow(pipeline_name, &ctx)
            } else {
                // Pure thin mode: single job with cuenv ci orchestration
                emit_thin_workflow(pipeline_name, &ctx)
            }
        }
        PipelineMode::Expanded => {
            // Expanded mode: all tasks as individual jobs with dependencies
            if ctx.tasks.is_empty() && !has_matrix_tasks(&ctx.pipeline_tasks) && !ctx.is_release {
                return Ok(Vec::new());
            }
            reject_job_if(pipeline_name, &ctx)?;
            reject_external_dependencies(pipeline_name, &ctx)?;
            reject_cleanups(pipeline_name, &ctx)?;
            if has_matrix_tasks(&ctx.pipeline_tasks) {
                matrix::emit_matrix_workflow(pipeline_name, &ctx)
            } else if ctx.is_release {
                emit_release_workflow(pipeline_name, &ctx)
            } else {
                emit_standard_workflow(pipeline_name, &ctx)
            }
        }
    }
}

/// Refuse two tasks whose names become one job id.
///
/// A job id replaces `.` and spaces in the task name with `-`, so `qa.test`
/// and `qa-test` would be one job: the later one replaces the earlier and the
/// workflow quietly runs only one of them, while a gate that names both still
/// passes. The tasks that are steps of a job do not get an id of their own;
/// the job does.
pub(super) fn reject_job_id_collisions(pipeline_name: &str, ctx: &PipelineContext) -> Result<()> {
    let names = ctx
        .regular_tasks()
        .into_iter()
        .filter(|task| ctx.batch_of(&task.id).is_none())
        .map(|task| task.id.as_str())
        .chain(ctx.batches.iter().map(|batch| batch.name.as_str()))
        .chain(ctx.pipeline_tasks.iter().map(|task| task.task_name()));
    let mut owners: BTreeMap<String, &str> = BTreeMap::new();
    for name in names {
        let id = batch::job_id(name);
        match owners.get(&id) {
            Some(first) if *first != name => {
                return Err(cuenv_core::Error::configuration(format!(
                    "pipeline '{pipeline_name}' has tasks '{first}' and '{name}', which would both become the job '{id}'; rename one of them"
                )));
            }
            Some(_) => {}
            None => {
                owners.insert(id, name);
            }
        }
    }
    Ok(())
}

/// Refuse `provider.github.if` on a pipeline whose workflow has a job per task.
///
/// The condition is the job-level `if` of a thin pipeline's single job. A
/// workflow with a job per task has no such job, so the condition would be
/// dropped and the pipeline would run when its author meant it to be skipped.
fn reject_job_if(pipeline_name: &str, ctx: &PipelineContext) -> Result<()> {
    let Some(condition) = ctx.github_config.if_condition.as_deref() else {
        return Ok(());
    };
    let layout = if has_matrix_tasks(&ctx.pipeline_tasks) {
        "has matrix tasks, so each entry runs in a job of its own"
    } else {
        "is expanded, so each task runs in a job of its own"
    };
    Err(cuenv_core::Error::configuration(format!(
        "pipeline '{pipeline_name}': `provider.github.if` ({condition:?}) is the `if` of a thin \
         pipeline's job, but this pipeline {layout}. Set `mode: \"thin\"` and remove its matrix \
         tasks to use it, or set `ci.github.if` on the tasks instead"
    )))
}

/// Refuse a workflow that runs each task in a job of its own when one of its
/// tasks names a `cleanup`.
///
/// A job ends when its steps do, and a job of its own for the cleanup would
/// run on another runner, after the state it must remove has gone. A thin
/// workflow runs `cuenv ci`, which runs the cleanup after the task in the
/// same job.
fn reject_cleanups(pipeline_name: &str, ctx: &PipelineContext) -> Result<()> {
    let Some((task, cleanup)) = ctx.tasks.iter().find_map(|task| {
        task.cleanup
            .first()
            .map(|cleanup| (task.id.as_str(), cleanup.as_str()))
    }) else {
        return Ok(());
    };
    let thin = if has_matrix_tasks(&ctx.pipeline_tasks) {
        "remove the matrix task, whose jobs each run one task"
    } else {
        "set `mode: \"thin\"` on the pipeline, so one job runs `cuenv ci`"
    };
    Err(cuenv_core::Error::configuration(format!(
        "pipeline '{pipeline_name}': task '{task}' names cleanup '{cleanup}'. This workflow runs \
         each task in a job of its own, which cannot run a cleanup after the task, in the job \
         that holds what it must clean up; {thin}, or remove the cleanup"
    )))
}

/// Refuse a workflow that runs each task in a job of its own
/// (`--skip-dependencies`) when one of its tasks depends on a task of
/// another project: no job of the workflow would run that task. A thin
/// workflow runs `cuenv ci`, which runs it in the same job.
fn reject_external_dependencies(pipeline_name: &str, ctx: &PipelineContext) -> Result<()> {
    let Some((task, dependency)) = ctx.tasks.iter().find_map(|task| {
        task.external_dependencies
            .first()
            .map(|dependency| (task.id.as_str(), dependency.as_str()))
    }) else {
        return Ok(());
    };
    let thin = if has_matrix_tasks(&ctx.pipeline_tasks) {
        "remove the matrix task, whose jobs each run one task"
    } else {
        "set `mode: \"thin\"` on the pipeline, so one job runs `cuenv ci`"
    };
    Err(cuenv_core::Error::configuration(format!(
        "pipeline '{pipeline_name}': task '{task}' depends on '{dependency}', a task of another \
         project. This workflow runs each task in a job of its own, which cannot run a task of \
         another project; {thin}"
    )))
}

/// Build pipeline context for a single project and pipeline.
fn build_project_pipeline_context(request: WorkflowRequest<'_>) -> Result<PipelineContext> {
    use cuenv_ci::compiler::{Compiler, CompilerOptions};

    let WorkflowRequest {
        project,
        pipeline_name,
        pipeline,
        module_projects,
    } = request;

    let ci = project
        .config
        .ci
        .as_ref()
        .ok_or_else(|| cuenv_core::Error::configuration("Project has no CI configuration"))?;
    let cuenv_source = project
        .config
        .config
        .as_ref()
        .and_then(|config| config.ci.as_ref())
        .and_then(|ci| ci.cuenv.as_ref())
        .map_or(cuenv_manifest::config::CuenvSource::Release, |cuenv| {
            cuenv.source
        });

    // Detect release pipelines by checking if they have release event triggers
    let is_release = pipeline.when.as_ref().is_some_and(|w| w.release.is_some());

    // Compute project_path for compiler (None if root, i.e., empty relative_path)
    let project_path_for_compiler = if project.relative_path.as_os_str().is_empty() {
        None
    } else {
        Some(project.relative_path.to_string_lossy().to_string())
    };

    let options = CompilerOptions {
        pipeline_name: Some(pipeline_name.to_string()),
        pipeline: Some(pipeline.clone()),
        ci_mode: true,
        module_root: Some(project.module_root.clone()),
        project_path: project_path_for_compiler.clone(),
        module_projects: Some(Arc::clone(module_projects)),
        ..Default::default()
    };
    let compiler = Compiler::with_options(project.config.clone(), options);
    let ir = compiler
        .compile()
        .map_err(|e| cuenv_core::Error::configuration(format!("Failed to compile project: {e}")))?;

    // Extract task names from pipeline tasks (which can be simple strings or matrix tasks)
    let flat_tasks = pipeline.flat_tasks();
    let pipeline_task_names: Vec<String> = flat_tasks
        .iter()
        .map(|t| t.task_name().to_string())
        .collect();

    // Get pipeline tasks (non-phase tasks)
    let filtered_tasks = cuenv_ci::pipeline::filter_tasks(&pipeline_task_names, ir.tasks.clone());

    // Combine phase tasks (bootstrap, setup, success, failure) with pipeline tasks
    let phase_tasks: Vec<cuenv_ci::ir::Task> =
        ir.tasks.into_iter().filter(|t| t.phase.is_some()).collect();
    let mut all_tasks = phase_tasks;
    all_tasks.extend(filtered_tasks);

    let batches = batch::resolve_batches(&batch::BatchRequest {
        pipeline_name,
        pipeline,
        is_release,
        tasks: &all_tasks,
    })?;

    // Use the compiler-derived trigger which includes paths from task inputs
    let trigger = ir
        .pipeline
        .trigger
        .unwrap_or_else(|| build_github_trigger_condition(pipeline_name, pipeline, ci));

    let remote_cache = project
        .config
        .cache
        .as_ref()
        .and_then(|c| c.remote.as_ref())
        .filter(|r| r.ci.is_some())
        .cloned();

    Ok(PipelineContext {
        is_release,
        cuenv_source,
        mode: pipeline.mode,
        github_config: ci.github_config_for_pipeline(pipeline_name)?,
        trigger,
        concurrency: pipeline.concurrency.clone(),
        gate: pipeline.gate.clone(),
        changes: pipeline.changes.clone(),
        project_name: Some(project.config.name.clone()),
        project_path: project_path_for_compiler,
        environment: pipeline.environment.clone(),
        runtimes: ir.runtimes,
        tasks: all_tasks,
        pipeline_tasks: flat_tasks.into_owned(),
        batches,
        remote_cache,
    })
}

/// Emit a release workflow using the `ReleaseWorkflowBuilder`.
fn emit_release_workflow(
    pipeline_name: &str,
    ctx: &PipelineContext,
) -> Result<Vec<(String, String)>> {
    use cuenv_github::workflow::ReleaseWorkflowBuilder;

    let ir = ctx.to_ir(pipeline_name);
    let emitter = ctx.github_emitter();
    let workflow = ReleaseWorkflowBuilder::new(emitter.clone()).build(&ir);

    let filename = emitter.workflow_filename(&ir);

    let yaml = emitter
        .serialize_workflow_with_pins(&workflow)
        .map_err(|e| {
            cuenv_core::Error::configuration(format!("Failed to serialize workflow: {e}"))
        })?;

    Ok(vec![(filename, yaml)])
}

/// Emit a thin mode workflow by delegating to the GitHub Actions emitter.
fn emit_thin_workflow(pipeline_name: &str, ctx: &PipelineContext) -> Result<Vec<(String, String)>> {
    let ir = ctx.to_ir(pipeline_name);
    let (filename, yaml) = ctx.github_emitter().emit_thin_workflow(&ir).map_err(|e| {
        cuenv_core::Error::configuration(format!("Failed to emit thin workflow: {e}"))
    })?;

    Ok(vec![(filename, yaml)])
}

fn runner_key(runs_on: &cuenv_github::workflow::schema::RunsOn) -> String {
    match runs_on {
        cuenv_github::workflow::schema::RunsOn::Label(label) => format!("label:{label}"),
        cuenv_github::workflow::schema::RunsOn::Labels(labels) => {
            format!("labels:{}", labels.join("|"))
        }
    }
}

fn runner_suffix(runs_on: &cuenv_github::workflow::schema::RunsOn) -> String {
    let raw = match runs_on {
        cuenv_github::workflow::schema::RunsOn::Label(label) => label.clone(),
        cuenv_github::workflow::schema::RunsOn::Labels(labels) => labels.join("-"),
    };

    raw.to_lowercase()
        .replace(['.', ' '], "-")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

fn prepend_need(job: &mut cuenv_github::workflow::schema::Job, dependency: &str) {
    if job.needs.iter().any(|need| need == dependency) {
        return;
    }

    let mut needs = Vec::with_capacity(job.needs.len() + 1);
    needs.push(dependency.to_string());
    needs.extend(job.needs.clone());
    job.needs = needs;
}

pub(super) fn pipeline_cuenv_setup(
    ctx: &PipelineContext,
    emitter: &cuenv_github::workflow::GitHubActionsEmitter,
    ir: &cuenv_ci::ir::IntermediateRepresentation,
) -> cuenv_github::workflow::CuenvSetup {
    let builds_nix_cuenv = ctx.cuenv_source == cuenv_manifest::config::CuenvSource::Nix
        && emitter.build_cuenv
        && ir
            .sorted_phase_tasks(cuenv_ci::ir::BuildStage::Setup)
            .iter()
            .any(|task| task.contributor.as_deref() == Some("cuenv"));

    if builds_nix_cuenv {
        cuenv_github::workflow::CuenvSetup::RealizeNixPackage
    } else {
        cuenv_github::workflow::CuenvSetup::BuildInJob
    }
}

pub(super) fn consumes_cuenv_bootstrap(
    cuenv_setup: cuenv_github::workflow::CuenvSetup,
    execution: cuenv_github::workflow::TaskExecution,
) -> bool {
    cuenv_setup == cuenv_github::workflow::CuenvSetup::RealizeNixPackage
        && execution == cuenv_github::workflow::TaskExecution::Orchestrated
}

#[derive(Clone, Copy)]
pub(super) struct BootstrapInput<'input> {
    pub(super) ir: &'input cuenv_ci::ir::IntermediateRepresentation,
    pub(super) emitter: &'input cuenv_github::workflow::GitHubActionsEmitter,
    pub(super) bootstrap_consumers: &'input HashSet<String>,
}

pub(super) fn inject_cuenv_bootstrap_jobs(
    jobs: &mut indexmap::IndexMap<String, cuenv_github::workflow::schema::Job>,
    input: BootstrapInput<'_>,
) {
    use cuenv_github::workflow::schema::RunsOn;
    use indexmap::IndexMap;
    let BootstrapInput {
        ir,
        emitter,
        bootstrap_consumers,
    } = input;

    if jobs.is_empty() || bootstrap_consumers.is_empty() {
        return;
    }

    let mut runners = IndexMap::<String, RunsOn>::new();
    for (job_id, job) in jobs.iter() {
        if !bootstrap_consumers.contains(job_id) {
            continue;
        }

        runners
            .entry(runner_key(&job.runs_on))
            .or_insert_with(|| job.runs_on.clone());
    }

    if runners.is_empty() {
        return;
    }

    let multiple_runners = runners.len() > 1;
    let mut runner_bootstrap_jobs = IndexMap::<String, String>::new();
    let mut bootstrap_jobs = IndexMap::<String, cuenv_github::workflow::schema::Job>::new();

    for (key, runs_on) in runners {
        let (bootstrap_job_id, display_name) = if multiple_runners {
            let suffix = runner_suffix(&runs_on);
            (
                format!("build-cuenv-{suffix}"),
                format!("build.cuenv ({suffix})"),
            )
        } else {
            ("build-cuenv".to_string(), "build.cuenv".to_string())
        };

        let Some(job) = emitter.build_cuenv_bootstrap_job(
            ir,
            cuenv_github::workflow::CuenvBootstrapJobOptions {
                runs_on,
                name: &display_name,
            },
        ) else {
            return;
        };

        runner_bootstrap_jobs.insert(key, bootstrap_job_id.clone());
        bootstrap_jobs.insert(bootstrap_job_id, job);
    }

    for (job_id, job) in jobs.iter_mut() {
        if !bootstrap_consumers.contains(job_id) {
            continue;
        }

        if let Some(bootstrap_job_id) = runner_bootstrap_jobs.get(&runner_key(&job.runs_on)) {
            prepend_need(job, bootstrap_job_id);
        }
    }

    let existing_jobs = std::mem::take(jobs);
    jobs.extend(bootstrap_jobs);
    jobs.extend(existing_jobs);
}

/// Emit a standard workflow using the `GitHubActionsEmitter`.
///
/// Builds jobs directly using `build_simple_job` which supports `project_path`
/// for setting working-directory in monorepo workflows.
pub(super) fn simple_job_execution(
    ctx: &PipelineContext,
    task: &cuenv_ci::ir::Task,
) -> cuenv_github::workflow::TaskExecution {
    let opted_in = task.github_execution == Some(cuenv_core::ci::TaskGitHubExecution::Direct);
    let is_direct_nix_job =
        !ctx.is_release && task.command.first().is_some_and(|command| command == "nix");

    if opted_in || is_direct_nix_job {
        cuenv_github::workflow::TaskExecution::Direct
    } else {
        cuenv_github::workflow::TaskExecution::Orchestrated
    }
}

pub(super) fn simple_job_options<'a>(
    ctx: &'a PipelineContext,
    task: &cuenv_ci::ir::Task,
    cuenv_setup: cuenv_github::workflow::CuenvSetup,
) -> cuenv_github::workflow::SimpleJobOptions<'a> {
    if simple_job_execution(ctx, task) == cuenv_github::workflow::TaskExecution::Direct {
        cuenv_github::workflow::SimpleJobOptions::direct(ctx.project_path.as_deref())
    } else {
        cuenv_github::workflow::SimpleJobOptions::orchestrated(
            ctx.environment.as_deref(),
            ctx.project_path.as_deref(),
        )
        .with_cuenv_setup(cuenv_setup)
    }
}

pub(super) fn emit_standard_workflow(
    pipeline_name: &str,
    ctx: &PipelineContext,
) -> Result<Vec<(String, String)>> {
    use cuenv_github::workflow::schema::Workflow;
    use indexmap::IndexMap;

    reject_job_id_collisions(pipeline_name, ctx)?;
    let ir = ctx.to_ir(pipeline_name);
    let emitter = ctx.github_emitter();
    let workflow_name = emitter.workflow_display_name(&ir);
    emitter
        .validate_workflow_permissions(&ir)
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
    cuenv_github::workflow::GitHubActionsEmitter::validate_custom_steps(&ir)
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
    let cuenv_setup = pipeline_cuenv_setup(ctx, &emitter, &ir);

    // Build jobs using build_simple_job (which supports project_path for working-directory)
    // Only iterate over regular tasks (non-phase tasks) - phase tasks are handled internally
    let mut jobs = IndexMap::new();
    let mut bootstrap_consumers = HashSet::new();
    let batch_input = batch::BatchJobInput {
        ctx,
        ir: &ir,
        emitter: &emitter,
        cuenv_setup,
    };
    for task in ctx.regular_tasks() {
        if batch_input.insert(&mut jobs, &mut bootstrap_consumers, &task.id) {
            continue;
        }
        let job_id = task.id.replace(['.', ' '], "-");
        let execution = simple_job_execution(ctx, task);
        let mut job =
            emitter.build_simple_job(task, &ir, &simple_job_options(ctx, task, cuenv_setup));
        job.needs = task
            .depends_on
            .iter()
            .map(|d| d.replace(['.', ' '], "-"))
            .collect();
        if consumes_cuenv_bootstrap(cuenv_setup, execution) {
            bootstrap_consumers.insert(job_id.clone());
        }
        jobs.insert(job_id, job);
    }

    batch::redirect_needs(pipeline_name, &mut jobs, &ctx.batches)?;
    inject_cuenv_bootstrap_jobs(
        &mut jobs,
        BootstrapInput {
            ir: &ir,
            emitter: &emitter,
            bootstrap_consumers: &bootstrap_consumers,
        },
    );

    let filename = emitter.workflow_filename(&ir);

    let mut workflow = Workflow {
        name: workflow_name,
        run_name: emitter.run_name.clone(),
        on: emitter.build_triggers(&ir, &filename),
        concurrency: Some(
            cuenv_github::workflow::GitHubActionsEmitter::build_workflow_concurrency(&ir),
        ),
        permissions: emitter.workflow_permissions(),
        env: IndexMap::new(),
        jobs,
    };
    emitter
        .apply_pipeline_changes_with_members(&ir, &mut workflow, &batch::member_jobs(&ctx.batches))
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
    emitter
        .apply_pipeline_gate(&ir, &mut workflow)
        .map_err(|e| cuenv_core::Error::configuration(e.to_string()))?;
    let yaml = emitter
        .serialize_workflow_with_pins(&workflow)
        .map_err(|e| {
            cuenv_core::Error::configuration(format!("Failed to serialize workflow: {e}"))
        })?;

    Ok(vec![(filename, yaml)])
}

/// Sanitize a workflow name for use as a filename.
pub(super) fn sanitize_workflow_name(name: &str) -> String {
    name.to_lowercase()
        .replace(' ', "-")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// Build GitHub Actions trigger condition from pipeline config.
fn build_github_trigger_condition(
    _pipeline_name: &str,
    pipeline: &cuenv_core::ci::Pipeline,
    _ci_config: &cuenv_core::ci::CI,
) -> cuenv_ci::ir::TriggerCondition {
    use cuenv_ci::ir::{ManualTriggerConfig, TriggerCondition, WorkflowDispatchInputDef};
    use cuenv_core::ci::ManualTrigger;

    let when = pipeline.when.as_ref();

    let branches = when
        .and_then(|w| w.branch.as_ref())
        .map_or_default(cuenv_core::ci::StringOrVec::to_vec);

    let tags = when
        .and_then(|w| w.tag.as_ref())
        .map_or_default(cuenv_core::ci::StringOrVec::to_vec);

    let pull_request = when
        .and_then(|w| w.pull_request.as_ref())
        .map(cuenv_core::ci::PullRequestTrigger::is_enabled);

    let pull_request_config = when
        .and_then(|w| w.pull_request.as_ref())
        .and_then(cuenv_core::ci::PullRequestTrigger::as_detailed)
        .map(|cfg| cuenv_ci::ir::PullRequestTriggerIr {
            types: cfg.types.clone(),
            branches: cfg.branches.clone(),
            paths: cfg.paths.clone(),
            paths_ignore: cfg.paths_ignore.clone(),
        });

    let merge_group = when
        .and_then(|w| w.merge_group.as_ref())
        .and_then(cuenv_core::ci::MergeGroupTrigger::resolved_types)
        .map(|types| cuenv_ci::ir::MergeGroupTriggerIr { types });

    let workflow_run = when.and_then(|w| w.workflow_run.as_ref()).map(|wr| {
        let types = if wr.types.is_empty() {
            vec!["completed".to_string()]
        } else {
            wr.types.clone()
        };
        cuenv_ci::ir::WorkflowRunTriggerIr {
            workflows: wr.workflows.clone(),
            types,
            branches: wr.branches.clone(),
        }
    });

    let scheduled = when
        .and_then(|w| w.scheduled.as_ref())
        .map_or_default(cuenv_core::ci::StringOrVec::to_vec);

    let release = when.and_then(|w| w.release.clone()).unwrap_or_default();

    let manual = when.and_then(|w| w.manual.as_ref()).map(|m| match m {
        ManualTrigger::Enabled(enabled) => ManualTriggerConfig {
            enabled: *enabled,
            inputs: BTreeMap::new(),
        },
        ManualTrigger::WithInputs(inputs) => ManualTriggerConfig {
            enabled: true,
            inputs: inputs
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        WorkflowDispatchInputDef {
                            description: v.description.clone(),
                            required: v.required.unwrap_or(false),
                            default: v.default.clone(),
                            input_type: v.input_type.clone(),
                            options: v.options.clone().unwrap_or_default(),
                        },
                    )
                })
                .collect(),
        },
    });

    TriggerCondition {
        branches,
        tags,
        pull_request,
        pull_request_config,
        merge_group,
        workflow_run,
        scheduled,
        release,
        manual,
        paths: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_file_must_be_a_name_not_a_path() {
        for ok in [None, Some("ci"), Some("pr-title.yml"), Some("a_b-1")] {
            assert!(validate_workflow_file("p", ok).is_ok(), "{ok:?}");
        }
        for bad in ["", ".yml", "../ci", "dir/ci", "ci.yaml", "my ci"] {
            let error = validate_workflow_file("p", Some(bad))
                .unwrap_err()
                .to_string();
            assert!(error.contains("must be a file name"), "{bad}: {error}");
        }
    }

    #[test]
    fn two_workflows_for_one_file_are_rejected() {
        let one = vec![("ci.yml".to_string(), String::new())];
        assert!(reject_duplicate_workflow_files(&one).is_ok());
        let two = vec![
            ("ci.yml".to_string(), String::new()),
            ("release.yml".to_string(), String::new()),
            ("ci.yml".to_string(), String::new()),
        ];
        let error = reject_duplicate_workflow_files(&two)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ci.yml"), "{error}");
    }
    use cuenv_ci::ir::{
        BuildStage, CachePolicy, IntermediateRepresentation, PipelineMetadata, Task,
    };
    use cuenv_core::ci::PipelineMode;
    use cuenv_github::workflow::schema::{Job, RunsOn};
    use indexmap::IndexMap;
    use std::collections::{BTreeMap, HashSet};
    use std::path::PathBuf;

    struct PhaseTaskFixture<'phase_task_fixture> {
        id: &'phase_task_fixture str,
        contributor: &'phase_task_fixture str,
        phase: BuildStage,
        priority: i32,
        label: &'phase_task_fixture str,
        command: &'phase_task_fixture [&'phase_task_fixture str],
    }

    fn make_ir(tasks: Vec<Task>) -> IntermediateRepresentation {
        IntermediateRepresentation {
            version: "1.5".to_string(),
            pipeline: PipelineMetadata {
                name: "ci".to_string(),
                mode: PipelineMode::Expanded,
                environment: None,
                requires_onepassword: false,
                project_name: None,
                project_path: None,
                trigger: None,
                concurrency: None,
                gate: None,
                changes: None,
                pipeline_tasks: vec![],
                pipeline_task_defs: vec![],
            },
            runtimes: vec![],
            tasks,
        }
    }

    fn make_phase_task(fixture: &PhaseTaskFixture<'_>) -> Task {
        Task {
            id: fixture.id.to_string(),
            runtime: None,
            command: fixture
                .command
                .iter()
                .map(|part| (*part).to_string())
                .collect(),
            shell: fixture.command.len() == 1,
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            resources: None,
            concurrency_group: None,
            inputs: vec![],
            outputs: vec![],
            depends_on: vec![],
            cache_policy: CachePolicy::Disabled,
            deployment: false,
            manual_approval: false,
            matrix: None,
            artifact_downloads: vec![],
            params: BTreeMap::new(),
            phase: Some(fixture.phase),
            label: Some(fixture.label.to_string()),
            priority: Some(fixture.priority),
            contributor: Some(fixture.contributor.to_string()),
            condition: None,
            github_task_filter: Vec::new(),
            github_permissions: std::collections::BTreeMap::new(),
            github_permissions_mode: cuenv_ci::ir::GitHubPermissionsMode::Inferred,
            github_execution: None,
            github_job: None,
            provider_hints: None,
            external_dependencies: Vec::new(),
            cleanup: Vec::new(),
        }
    }

    fn make_job(runs_on: RunsOn) -> Job {
        Job {
            permissions: None,
            name: Some("job".to_string()),
            runs_on,
            needs: Vec::new(),
            if_condition: None,
            outputs: IndexMap::new(),
            strategy: None,
            environment: None,
            container: None,
            defaults: None,
            env: IndexMap::new(),
            concurrency: None,
            continue_on_error: None,
            timeout_minutes: None,
            steps: Vec::new(),
        }
    }

    fn write_stale_hestia_gc_workflow(
        temp_dir: &tempfile::TempDir,
    ) -> std::result::Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
        let workflows_dir = temp_dir.path().join(".github/workflows");
        std::fs::create_dir_all(&workflows_dir)?;
        let workflow_path = workflows_dir.join(cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME);
        std::fs::write(&workflow_path, "# Generated by cuenv\n")?;
        Ok((workflows_dir, workflow_path))
    }

    fn make_regular_task(id: &str) -> Task {
        Task {
            id: id.to_string(),
            runtime: None,
            command: vec!["cargo".to_string(), "test".to_string()],
            shell: false,
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            resources: None,
            concurrency_group: None,
            inputs: vec![],
            outputs: vec![],
            depends_on: vec![],
            cache_policy: CachePolicy::Disabled,
            deployment: false,
            manual_approval: false,
            matrix: None,
            artifact_downloads: vec![],
            params: BTreeMap::new(),
            phase: None,
            label: None,
            priority: None,
            contributor: None,
            condition: None,
            github_task_filter: Vec::new(),
            github_permissions: std::collections::BTreeMap::new(),
            github_permissions_mode: cuenv_ci::ir::GitHubPermissionsMode::Inferred,
            github_execution: None,
            github_job: None,
            provider_hints: None,
            external_dependencies: Vec::new(),
            cleanup: Vec::new(),
        }
    }

    fn make_bootstrap_ir() -> IntermediateRepresentation {
        make_ir(vec![
            make_phase_task(&PhaseTaskFixture {
                id: "cuenv:contributor:nix.install",
                contributor: "nix",
                phase: BuildStage::Bootstrap,
                priority: 0,
                label: "Install Nix",
                command: &["install nix"],
            }),
            make_phase_task(&PhaseTaskFixture {
                id: "cuenv:contributor:cuenv.setup",
                contributor: "cuenv",
                phase: BuildStage::Setup,
                priority: 10,
                label: "Build cuenv (nix)",
                command: &["nix build .#cuenv"],
            }),
        ])
    }

    fn make_pipeline_context(
        cuenv_source: cuenv_manifest::config::CuenvSource,
        tasks: Vec<Task>,
    ) -> PipelineContext {
        PipelineContext {
            is_release: false,
            cuenv_source,
            mode: PipelineMode::Expanded,
            github_config: cuenv_github::config::GitHubConfig::default(),
            trigger: cuenv_ci::ir::TriggerCondition::default(),
            concurrency: None,
            gate: None,
            changes: None,
            project_name: Some("test".to_string()),
            project_path: None,
            environment: None,
            runtimes: vec![],
            tasks,
            pipeline_tasks: vec![cuenv_core::ci::PipelineTask::Simple(
                cuenv_core::ci::TaskRef::from_name("build"),
            )],
            batches: Vec::new(),
            remote_cache: None,
        }
    }

    fn cache_pipeline_context(tasks: Vec<Task>) -> PipelineContext {
        use cuenv_core::manifest::{CacheAuth, CacheProtocol, RemoteCache, RemoteCacheCi};

        let mut ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);
        ctx.trigger.branches = vec!["main".into()];
        ctx.remote_cache = Some(RemoteCache {
            endpoint: "https://cache.example.com".into(),
            protocol: CacheProtocol::Http,
            instance: "ci".into(),
            upload: true,
            auth: Some(CacheAuth {
                bearer_token_env: Some("CACHE_TOKEN".into()),
                header: None,
                credential_helper: None,
            }),
            tls: None,
            ci: Some(RemoteCacheCi {
                read_secret: Some("CACHE_READ".into()),
                write_secret: Some("CACHE_WRITE".into()),
                write_environment: Some("cache-write".into()),
                ..Default::default()
            }),
        });
        ctx
    }

    fn workflow_step<'workflow>(
        job: &'workflow serde_yaml::Value,
        command: &str,
    ) -> Option<&'workflow serde_yaml::Value> {
        job["steps"]
            .as_sequence()?
            .iter()
            .find(|step| step["run"].as_str() == Some(command))
    }

    #[test]
    fn expanded_workflow_only_gives_task_steps_cache_credentials()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut tasks = make_bootstrap_ir().tasks;
        tasks.push(make_regular_task("build"));
        let mut direct = make_regular_task("native");
        direct.command = vec!["nix".into(), "build".into(), ".#package".into()];
        tasks.push(direct);
        let ctx = cache_pipeline_context(tasks);

        let workflows = emit_standard_workflow("default", &ctx)?;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&workflows[0].1)?;
        let jobs = &yaml["jobs"];
        let build = &jobs["build"];
        assert_eq!(build["environment"].as_str(), Some("cache-write"));
        let step = workflow_step(build, "cuenv task build --skip-dependencies")
            .ok_or("missing orchestrated step")?;
        assert_eq!(
            step["env"]["CACHE_TOKEN"].as_str(),
            Some("${{ secrets.CACHE_WRITE }}")
        );
        assert_eq!(
            step["env"]["CUENV_REMOTE_CACHE_UPLOAD"].as_str(),
            Some("true")
        );
        assert!(jobs["native"]["environment"].is_null());
        assert!(workflow_step(&jobs["native"], "nix build .#package").is_some());
        for job in [build, &jobs["native"], &jobs["build-cuenv"]] {
            assert!(job["env"]["CACHE_TOKEN"].is_null());
            for other in job["steps"].as_sequence().ok_or("missing job steps")? {
                if other != step {
                    assert!(other["env"]["CACHE_TOKEN"].is_null());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn matrix_workflow_preserves_approval_when_cache_write_environment_conflicts()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        use cuenv_core::ci::{MatrixTask, PipelineTask, TaskRef};

        let mut aggregate = make_regular_task("aggregate");
        aggregate.manual_approval = true;
        let mut ctx = cache_pipeline_context(vec![make_regular_task("build"), aggregate]);
        ctx.pipeline_tasks = vec![
            PipelineTask::Matrix(MatrixTask {
                task_type: None,
                task: TaskRef::from_name("build"),
                matrix: BTreeMap::from([("arch".into(), vec!["linux-x64".into()])]),
                artifacts: None,
                params: None,
            }),
            PipelineTask::Matrix(MatrixTask {
                task_type: None,
                task: TaskRef::from_name("aggregate"),
                matrix: BTreeMap::new(),
                artifacts: None,
                params: None,
            }),
        ];

        let workflows = matrix::emit_matrix_workflow("default", &ctx)?;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&workflows[0].1)?;
        let build = &yaml["jobs"]["build-linux-x64"];
        let aggregate = &yaml["jobs"]["aggregate"];
        assert_eq!(build["environment"].as_str(), Some("cache-write"));
        assert_eq!(aggregate["environment"].as_str(), Some("production"));
        let build_step = workflow_step(build, "cuenv task build --skip-dependencies")
            .ok_or("missing matrix task step")?;
        let aggregate_step = workflow_step(aggregate, "cuenv task aggregate --skip-dependencies")
            .ok_or("missing aggregation task step")?;
        assert_eq!(
            build_step["env"]["CACHE_TOKEN"].as_str(),
            Some("${{ secrets.CACHE_WRITE }}")
        );
        assert_eq!(
            aggregate_step["env"]["CACHE_TOKEN"].as_str(),
            Some("${{ secrets.CACHE_READ }}")
        );
        assert_eq!(
            aggregate_step["env"]["CUENV_REMOTE_CACHE_UPLOAD"].as_str(),
            Some("false")
        );

        ctx.trigger.pull_request = Some(true);
        let workflows = matrix::emit_matrix_workflow("default", &ctx)?;
        assert!(!workflows[0].1.contains("secrets.CACHE_WRITE"));
        assert!(workflows[0].1.contains("secrets.CACHE_READ"));
        Ok(())
    }

    #[test]
    fn dedicated_binary_release_workflow_disables_remote_cache()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut ctx = cache_pipeline_context(make_bootstrap_ir().tasks);
        ctx.is_release = true;
        let workflows = emit_release_workflow("release", &ctx)?;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&workflows[0].1)?;
        assert!(!workflows[0].1.contains("CACHE_TOKEN"));
        assert!(!workflows[0].1.contains("cache-write"));
        let jobs = &yaml["jobs"];
        for (job, command) in [
            (
                "build",
                "cuenv release binaries --build-only --target ${{ matrix.target }}",
            ),
            ("publish", "cuenv release binaries --publish-only"),
        ] {
            let step = workflow_step(&jobs[job], command).ok_or("missing binary release step")?;
            assert_eq!(step["env"]["CUENV_REMOTE_CACHE"].as_str(), Some(""));
            assert_eq!(
                step["env"]["CUENV_REMOTE_CACHE_UPLOAD"].as_str(),
                Some("false")
            );
        }
        Ok(())
    }

    #[test]
    fn a_job_per_task_workflow_refuses_a_pipeline_job_condition() {
        let mut ctx = make_pipeline_context(
            cuenv_manifest::config::CuenvSource::Release,
            vec![make_regular_task("build")],
        );

        // Without a condition, nothing is refused.
        assert!(reject_job_if("default", &ctx).is_ok());

        ctx.github_config.if_condition = Some("github.event_name == 'push'".to_string());
        let error = reject_job_if("default", &ctx)
            .expect_err("an expanded pipeline has no single job to skip")
            .to_string();
        assert!(error.contains("pipeline 'default'"), "{error}");
        assert!(error.contains("github.event_name == 'push'"), "{error}");
        assert!(error.contains("is expanded"), "{error}");

        // A matrix runs each entry in a job of its own, whatever the mode.
        ctx.pipeline_tasks = vec![cuenv_core::ci::PipelineTask::Matrix(
            cuenv_core::ci::MatrixTask {
                task_type: Some("matrix".to_string()),
                task: cuenv_core::ci::TaskRef::from_name("build"),
                matrix: BTreeMap::from([("arch".to_string(), vec!["x86".to_string()])]),
                artifacts: None,
                params: None,
            },
        )];
        let error = reject_job_if("default", &ctx)
            .expect_err("a matrix has no single job to skip")
            .to_string();
        assert!(error.contains("has matrix tasks"), "{error}");
    }

    #[test]
    fn a_job_per_task_workflow_refuses_a_cleanup() {
        let mut test = make_regular_task("test");
        test.cleanup = vec!["down".to_string()];
        let mut ctx = make_pipeline_context(
            cuenv_manifest::config::CuenvSource::Release,
            vec![make_regular_task("down"), test],
        );

        let error = reject_cleanups("default", &ctx)
            .expect_err("a job of its own cannot run it after the task")
            .to_string();
        assert!(
            error.contains("task 'test' names cleanup 'down'"),
            "{error}"
        );
        assert!(error.contains("mode: \"thin\""), "{error}");

        // A matrix runs each entry in a job of its own, whatever the mode.
        ctx.pipeline_tasks = vec![cuenv_core::ci::PipelineTask::Matrix(
            cuenv_core::ci::MatrixTask {
                task_type: Some("matrix".to_string()),
                task: cuenv_core::ci::TaskRef::from_name("test"),
                matrix: BTreeMap::from([("arch".to_string(), vec!["x86".to_string()])]),
                artifacts: None,
                params: None,
            },
        )];
        let error = reject_cleanups("default", &ctx)
            .expect_err("a matrix cannot run it")
            .to_string();
        assert!(error.contains("remove the matrix task"), "{error}");

        // Without one, nothing is refused.
        let ctx = make_pipeline_context(
            cuenv_manifest::config::CuenvSource::Release,
            vec![make_regular_task("build")],
        );
        assert!(reject_cleanups("default", &ctx).is_ok());
    }

    #[test]
    fn a_job_per_task_workflow_refuses_a_task_of_another_project() {
        let mut site = make_regular_task("site");
        site.external_dependencies = vec!["#content:build".to_string()];
        let mut ctx = make_pipeline_context(
            cuenv_manifest::config::CuenvSource::Release,
            vec![make_regular_task("build"), site],
        );

        let error = reject_external_dependencies("default", &ctx)
            .expect_err("an expanded pipeline cannot run it")
            .to_string();
        assert!(
            error.contains("task 'site' depends on '#content:build', a task of another project"),
            "{error}"
        );
        assert!(error.contains("mode: \"thin\""), "{error}");

        // A matrix runs each entry in a job of its own, whatever the mode.
        ctx.pipeline_tasks = vec![cuenv_core::ci::PipelineTask::Matrix(
            cuenv_core::ci::MatrixTask {
                task_type: Some("matrix".to_string()),
                task: cuenv_core::ci::TaskRef::from_name("site"),
                matrix: BTreeMap::from([("arch".to_string(), vec!["x86".to_string()])]),
                artifacts: None,
                params: None,
            },
        )];
        let error = reject_external_dependencies("default", &ctx)
            .expect_err("a matrix cannot run it")
            .to_string();
        assert!(error.contains("remove the matrix task"), "{error}");

        // Without one, nothing is refused.
        ctx.tasks = vec![make_regular_task("build")];
        assert!(reject_external_dependencies("default", &ctx).is_ok());
    }

    #[test]
    fn nix_source_standard_workflow_realizes_bootstrapped_cuenv_package() -> cuenv_core::Result<()>
    {
        let mut tasks = make_bootstrap_ir().tasks;
        tasks.push(make_regular_task("build"));
        let ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);

        let workflows = emit_standard_workflow("ci", &ctx)?;

        assert_eq!(workflows.len(), 1);
        let workflow = &workflows[0].1;
        let document: serde_yaml::Value =
            serde_yaml::from_str(workflow).expect("valid workflow YAML");
        assert!(document.get("permissions").is_none());
        for job in document["jobs"]
            .as_mapping()
            .expect("workflow jobs")
            .values()
        {
            assert_eq!(job["permissions"]["contents"].as_str(), Some("read"));
        }
        assert!(workflow.contains("build.cuenv"), "{workflow}");
        assert_eq!(document["jobs"]["build"]["needs"][0], "build-cuenv");
        assert!(
            workflow.contains("nix build .#cuenv --no-link --print-out-paths"),
            "{workflow}"
        );
        assert!(workflow.contains("$cuenv_package/bin"), "{workflow}");
        assert!(!workflow.contains("cuenv-bootstrap"), "{workflow}");
        assert!(!workflow.contains("-artifact@"), "{workflow}");
        Ok(())
    }

    #[test]
    fn bootstrap_injection_skips_all_direct_jobs() {
        let ir = make_bootstrap_ir();
        let emitter = cuenv_github::workflow::GitHubActionsEmitter::new().with_nix();
        let mut jobs = IndexMap::new();
        jobs.insert(
            "checks-nextest".to_string(),
            make_job(RunsOn::Label("ubuntu-latest".to_string())),
        );

        inject_cuenv_bootstrap_jobs(
            &mut jobs,
            BootstrapInput {
                ir: &ir,
                emitter: &emitter,
                bootstrap_consumers: &HashSet::new(),
            },
        );

        assert!(!jobs.contains_key("build-cuenv"));
        assert_eq!(jobs["checks-nextest"].needs, [] as [String; 0]);
    }

    #[test]
    fn nix_matrix_checks_execute_directly_without_bootstrap() -> cuenv_core::Result<()> {
        let mut tasks = make_bootstrap_ir().tasks;
        let mut prepare = make_regular_task("prepare");
        prepare.command = vec!["nix".into(), "build".into(), ".#inputs".into()];
        tasks.push(prepare);
        let mut check = make_regular_task("darwin.nextest");
        check.command = vec![
            "nix".into(),
            "build".into(),
            ".#checks.aarch64-darwin.cuenv-nextest".into(),
        ];
        check.depends_on = vec!["prepare".into()];
        check.env.insert("NIX_BUILD_CORES".into(), "4".into());
        tasks.push(check);
        let mut ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);
        ctx.github_config.runner = Some(cuenv_core::ci::StringOrVec::String("macos-14".into()));
        ctx.project_path = Some("tools/cli".into());
        ctx.pipeline_tasks = vec![cuenv_core::ci::PipelineTask::Matrix(
            cuenv_core::ci::MatrixTask {
                task_type: None,
                task: cuenv_core::ci::TaskRef::from_name("darwin.nextest"),
                matrix: BTreeMap::from([("arch".into(), vec!["darwin-arm64".into()])]),
                artifacts: None,
                params: None,
            },
        )];

        let workflows = matrix::emit_matrix_workflow("ci", &ctx)?;
        let document: serde_yaml::Value =
            serde_yaml::from_str(&workflows[0].1).expect("valid matrix workflow");
        let jobs = &document["jobs"];
        assert!(jobs.get("build-cuenv").is_none());
        let job = &jobs["darwin-nextest-darwin-arm64"];
        assert_eq!(job["runs-on"].as_str(), Some("macos-14"));
        assert_eq!(job["needs"][0].as_str(), Some("prepare"));
        assert!(jobs.get("prepare").is_some());
        let steps = job["steps"].as_sequence().expect("matrix steps");
        let check = steps
            .iter()
            .find(|step| step["name"].as_str() == Some("darwin.nextest (darwin-arm64)"))
            .expect("check step");
        assert_eq!(
            check["run"].as_str(),
            Some("nix build .#checks.aarch64-darwin.cuenv-nextest")
        );
        assert_eq!(check["env"]["NIX_BUILD_CORES"].as_str(), Some("4"));
        assert_eq!(check["env"]["CUENV_ARCH"].as_str(), Some("darwin-arm64"));
        assert_eq!(check["working-directory"].as_str(), Some("tools/cli"));
        assert!(steps.iter().all(|step| {
            !step["uses"]
                .as_str()
                .is_some_and(|action| action.contains("artifact"))
                && step["name"].as_str() != Some("Build cuenv (nix)")
        }));
        Ok(())
    }

    #[test]
    fn release_nix_matrix_keeps_orchestrated_bootstrap() -> cuenv_core::Result<()> {
        let mut tasks = make_bootstrap_ir().tasks;
        let mut build = make_regular_task("release.build");
        build.command = vec!["nix".into(), "build".into(), ".#cuenv".into()];
        tasks.push(build);
        let mut ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);
        ctx.is_release = true;
        ctx.pipeline_tasks = vec![cuenv_core::ci::PipelineTask::Matrix(
            cuenv_core::ci::MatrixTask {
                task_type: None,
                task: cuenv_core::ci::TaskRef::from_name("release.build"),
                matrix: BTreeMap::from([("arch".into(), vec!["linux-x64".into()])]),
                artifacts: None,
                params: None,
            },
        )];

        let workflows = matrix::emit_matrix_workflow("release", &ctx)?;
        let document: serde_yaml::Value =
            serde_yaml::from_str(&workflows[0].1).expect("valid release matrix workflow");
        let jobs = &document["jobs"];
        assert!(jobs.get("build-cuenv").is_some());
        let job = &jobs["release-build-linux-x64"];
        assert_eq!(job["needs"][0].as_str(), Some("build-cuenv"));
        let steps = job["steps"].as_sequence().expect("release steps");
        assert!(steps.iter().any(|step| {
            step["run"].as_str() == Some("cuenv task release.build --skip-dependencies")
        }));
        assert!(steps.iter().any(|step| {
            step["run"]
                .as_str()
                .is_some_and(|script| script.contains("echo \"$cuenv_package/bin\""))
        }));
        assert!(!workflows[0].1.contains("cuenv-bootstrap"));
        Ok(())
    }

    #[test]
    fn release_matrix_task_opting_in_runs_directly_without_bootstrap() -> cuenv_core::Result<()> {
        let mut tasks = make_bootstrap_ir().tasks;
        let mut build = make_regular_task("release.build");
        build.command = vec!["nix".into(), "develop".into()];
        build.github_execution = Some(cuenv_core::ci::TaskGitHubExecution::Direct);
        build.outputs.push(cuenv_ci::ir::OutputDeclaration {
            path: "target/release/tool".into(),
            output_type: cuenv_ci::ir::OutputType::Orchestrator,
        });
        tasks.push(build);
        tasks.push(make_regular_task("publish"));
        let mut ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);
        ctx.is_release = true;
        ctx.github_config.runners = Some(cuenv_core::ci::RunnerMapping {
            arch: Some(std::collections::HashMap::from([(
                "darwin-arm64".to_string(),
                "macos-14".to_string(),
            )])),
        });
        ctx.pipeline_tasks = vec![
            cuenv_core::ci::PipelineTask::Matrix(cuenv_core::ci::MatrixTask {
                task_type: None,
                task: cuenv_core::ci::TaskRef::from_name("release.build"),
                matrix: BTreeMap::from([("arch".into(), vec!["darwin-arm64".into()])]),
                artifacts: None,
                params: None,
            }),
            cuenv_core::ci::PipelineTask::Simple(cuenv_core::ci::TaskRef::from_name("publish")),
        ];

        let workflows = matrix::emit_matrix_workflow("release", &ctx)?;
        let document: serde_yaml::Value =
            serde_yaml::from_str(&workflows[0].1).expect("valid release matrix workflow");
        let jobs = document["jobs"].as_mapping().expect("workflow jobs");

        let build_job = &jobs["release-build-darwin-arm64"];
        assert_eq!(build_job["runs-on"].as_str(), Some("macos-14"));
        assert!(build_job.get("needs").is_none());
        let steps = build_job["steps"].as_sequence().expect("build steps");
        assert!(steps.iter().any(|step| {
            step["name"].as_str() == Some("release.build (darwin-arm64)")
                && step["run"].as_str() == Some("nix develop")
        }));
        assert!(steps.iter().all(|step| {
            !matches!(
                step["name"].as_str(),
                Some("Add cuenv to PATH" | "Build cuenv (nix)")
            )
        }));
        assert!(
            steps
                .iter()
                .any(|step| { step["with"]["path"].as_str() == Some("target/release/tool") })
        );

        // Tasks that did not opt in keep their bootstrap, and only on their runner.
        let bootstrap_jobs: Vec<_> = jobs
            .keys()
            .filter_map(serde_yaml::Value::as_str)
            .filter(|id| id.starts_with("build-cuenv"))
            .collect();
        assert_eq!(bootstrap_jobs, ["build-cuenv"]);
        assert_eq!(jobs["publish"]["needs"][0].as_str(), Some("build-cuenv"));
        assert_eq!(
            jobs["build-cuenv"]["runs-on"].as_str(),
            Some("ubuntu-latest")
        );
        Ok(())
    }

    fn arch_matrix(
        task: &str,
        matrix: BTreeMap<String, Vec<String>>,
    ) -> cuenv_core::ci::PipelineTask {
        cuenv_core::ci::PipelineTask::Matrix(cuenv_core::ci::MatrixTask {
            task_type: None,
            task: cuenv_core::ci::TaskRef::from_name(task),
            matrix,
            artifacts: None,
            params: None,
        })
    }

    /// Issue 633: no job carries a matrix task's own id, so a dependent
    /// needs every variant it expanded into.
    #[test]
    fn a_dependent_of_a_matrix_task_needs_every_variant() -> cuenv_core::Result<()> {
        let mut tasks = make_bootstrap_ir().tasks;
        tasks.push(make_regular_task("build"));
        let mut publish = make_regular_task("publish");
        publish.depends_on = vec!["build".into()];
        tasks.push(publish);
        let mut announce = make_regular_task("announce");
        announce.depends_on = vec!["publish".into(), "build".into()];
        tasks.push(announce);
        let mut ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);
        ctx.pipeline_tasks = vec![
            arch_matrix(
                "build",
                BTreeMap::from([(
                    "arch".into(),
                    vec!["linux-x64".into(), "linux-arm64".into()],
                )]),
            ),
            cuenv_core::ci::PipelineTask::Simple(cuenv_core::ci::TaskRef::from_name("publish")),
        ];

        let workflows = matrix::emit_matrix_workflow("release", &ctx)?;
        let document: serde_yaml::Value =
            serde_yaml::from_str(&workflows[0].1).expect("valid matrix workflow");
        let jobs = &document["jobs"];
        assert!(jobs.get("build").is_none());
        let needs = |job: &str| -> Vec<String> {
            jobs[job]["needs"].as_sequence().map_or_default(|needs| {
                needs
                    .iter()
                    .filter_map(|need| need.as_str().map(str::to_string))
                    .collect()
            })
        };
        // A direct pipeline task.
        let publish_needs = needs("publish");
        assert!(publish_needs.contains(&"build-linux-arm64".to_string()));
        assert!(publish_needs.contains(&"build-linux-x64".to_string()));
        assert!(!publish_needs.contains(&"build".to_string()));
        // A transitive dependency job.
        assert_eq!(
            needs("announce")
                .into_iter()
                .filter(|need| need != "build-cuenv")
                .collect::<Vec<_>>(),
            ["publish", "build-linux-arm64", "build-linux-x64"]
        );
        Ok(())
    }

    #[test]
    fn a_matrix_dimension_other_than_arch_is_refused() {
        let mut tasks = make_bootstrap_ir().tasks;
        tasks.push(make_regular_task("test"));
        let mut ctx = make_pipeline_context(cuenv_manifest::config::CuenvSource::Nix, tasks);
        ctx.pipeline_tasks = vec![arch_matrix(
            "test",
            BTreeMap::from([("node".into(), vec!["20".into(), "22".into()])]),
        )];

        let error = matrix::emit_matrix_workflow("ci", &ctx).unwrap_err();
        assert!(
            error.to_string().contains("only the `arch` dimension"),
            "{error}"
        );
    }

    #[test]
    fn bootstrap_injection_targets_only_orchestrated_runner_consumers() {
        let ir = make_bootstrap_ir();
        let emitter = cuenv_github::workflow::GitHubActionsEmitter::new().with_nix();
        let mut jobs = IndexMap::new();
        jobs.insert(
            "checks-nextest".to_string(),
            make_job(RunsOn::Label("macos-14".to_string())),
        );
        jobs.insert(
            "publish-github".to_string(),
            make_job(RunsOn::Label("ubuntu-latest".to_string())),
        );
        let bootstrap_consumers = HashSet::from(["publish-github".to_string()]);

        inject_cuenv_bootstrap_jobs(
            &mut jobs,
            BootstrapInput {
                ir: &ir,
                emitter: &emitter,
                bootstrap_consumers: &bootstrap_consumers,
            },
        );

        assert_eq!(jobs.len(), 3);
        assert!(jobs.contains_key("build-cuenv"));
        assert_eq!(jobs["checks-nextest"].needs, [] as [String; 0]);
        assert_eq!(jobs["publish-github"].needs, vec!["build-cuenv"]);

        let bootstrap = &jobs["build-cuenv"];
        assert!(matches!(
            bootstrap.runs_on,
            RunsOn::Label(ref label) if label == "ubuntu-latest"
        ));
        assert!(
            bootstrap
                .steps
                .iter()
                .all(|step| step.uses.as_deref() != Some("actions/upload-artifact@v7"))
        );
    }

    #[test]
    fn disabled_hestia_removes_stale_gc_workflow()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let (workflows_dir, workflow_path) = write_stale_hestia_gc_workflow(&temp_dir)?;
        let stale_workflows = [cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME];

        let output = sync_github_workflow_files(GithubWorkflowFilesSyncRequest {
            workflows_dir: &workflows_dir,
            workflows: &[],
            stale_workflows: &stale_workflows,
            options: CiSyncOptions {
                dry_run: cuenv_core::DryRun::No,
                check: false,
                provider: None,
            },
        })?;

        assert_eq!(output, "GitHub: Removed cuenv-hestia-cache-gc.yml");
        assert!(!workflow_path.exists());
        Ok(())
    }

    #[test]
    fn disabled_hestia_dry_run_reports_stale_gc_workflow_without_removing_it()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let (workflows_dir, workflow_path) = write_stale_hestia_gc_workflow(&temp_dir)?;
        let stale_workflows = [cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME];

        let output = sync_github_workflow_files(GithubWorkflowFilesSyncRequest {
            workflows_dir: &workflows_dir,
            workflows: &[],
            stale_workflows: &stale_workflows,
            options: CiSyncOptions {
                dry_run: cuenv_core::DryRun::Yes,
                check: false,
                provider: None,
            },
        })?;

        assert_eq!(output, "GitHub: Would remove cuenv-hestia-cache-gc.yml");
        assert!(workflow_path.exists());
        Ok(())
    }

    #[test]
    fn disabled_hestia_check_rejects_stale_gc_workflow()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let temp_dir = tempfile::tempdir()?;
        let (workflows_dir, workflow_path) = write_stale_hestia_gc_workflow(&temp_dir)?;
        let stale_workflows = [cuenv_github::workflow::HESTIA_GC_WORKFLOW_FILENAME];

        let result = sync_github_workflow_files(GithubWorkflowFilesSyncRequest {
            workflows_dir: &workflows_dir,
            workflows: &[],
            stale_workflows: &stale_workflows,
            options: CiSyncOptions {
                dry_run: cuenv_core::DryRun::No,
                check: true,
                provider: None,
            },
        });
        let Err(error) = result else {
            return Err(std::io::Error::other(
                "check mode unexpectedly accepted a stale Hestia GC workflow",
            )
            .into());
        };

        assert!(
            error
                .to_string()
                .contains("cuenv-hestia-cache-gc.yml (stale)")
        );
        assert!(workflow_path.exists());
        Ok(())
    }
}
