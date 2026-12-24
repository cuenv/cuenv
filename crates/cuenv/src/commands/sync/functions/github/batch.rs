//! Jobs that run several tasks as steps: the `jobs` of an expanded pipeline.
//!
//! A job is how the workflow groups tasks, not something that runs. Each
//! member still gets a step of its own, `cuenv task <member>
//! --skip-dependencies`, so it is reported on its own and keeps its secrets
//! and environment; the job pays for checkout and setup once.

use super::implementation::{self, PipelineContext};
use cuenv_ci::ir::Task;
use cuenv_core::Result;
use cuenv_core::ci::{Pipeline, PipelineJob, PipelineMode, PipelineTask, TaskGitHubJobConfig};
use cuenv_github::workflow::schema::Job;
use indexmap::IndexMap;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A job of the pipeline with the tasks it runs worked out.
#[derive(Debug, Clone)]
pub(super) struct ResolvedBatch {
    /// The job's name, which is its id once sanitized.
    pub(super) name: String,
    /// What the job is built for: its name, runner, timeout and token setting.
    pub(super) task: Task,
    /// The tasks the job runs, each after the ones it depends on.
    pub(super) members: Vec<Task>,
}

impl ResolvedBatch {
    /// The id of the job in the workflow.
    pub(super) fn job_id(&self) -> String {
        job_id(&self.name)
    }

    /// The jobs that must finish first: those of the tasks the members depend
    /// on that the job does not run itself.
    fn needs(&self) -> Vec<String> {
        let own: HashSet<&str> = self.members.iter().map(|m| m.id.as_str()).collect();
        let mut needs = Vec::new();
        for dependency in self.members.iter().flat_map(|m| &m.depends_on) {
            let id = job_id(dependency);
            if !own.contains(dependency.as_str()) && !needs.contains(&id) {
                needs.push(id);
            }
        }
        needs
    }
}

pub(super) fn job_id(name: &str) -> String {
    name.replace(['.', ' '], "-")
}

/// What the workflow of a pipeline needs to know to emit its jobs.
pub(super) struct BatchRequest<'request> {
    pub(super) pipeline_name: &'request str,
    pub(super) pipeline: &'request Pipeline,
    pub(super) is_release: bool,
    /// The tasks the workflow runs (not the phase tasks).
    pub(super) tasks: &'request [Task],
}

/// Work out the jobs of a pipeline.
///
/// # Errors
///
/// A configuration error names the job and what keeps it from being one job:
/// a pipeline that does not emit a job per task, a member that is not a task
/// of the workflow or is also run alone, or a member that needs a job of its
/// own (its own runner, container, environment and the like).
pub(super) fn resolve_batches(request: &BatchRequest<'_>) -> Result<Vec<ResolvedBatch>> {
    let BatchRequest {
        pipeline_name,
        pipeline,
        is_release,
        tasks,
    } = *request;
    let jobs: Vec<&PipelineJob> = pipeline.jobs().collect();
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    if pipeline.mode != PipelineMode::Expanded {
        return Err(error(
            pipeline_name,
            "declares jobs, which only a pipeline with `mode: \"expanded\"` emits: a thin pipeline \
             runs every task in one job already",
        ));
    }
    if is_release {
        return Err(error(
            pipeline_name,
            "declares jobs, which a release pipeline does not take",
        ));
    }

    let alone: HashSet<&str> = pipeline
        .tasks
        .iter()
        .filter(|entry| entry.as_job().is_none())
        .map(PipelineTask::task_name)
        .collect();
    let mut batches: Vec<ResolvedBatch> = Vec::new();
    for job in jobs {
        let batch = resolve_batch(request, job, &alone)?;
        if let Some(other) = batches
            .iter()
            .find(|other| other.job_id() == batch.job_id())
        {
            return Err(error(
                pipeline_name,
                &format!(
                    "has two jobs, '{}' and '{}', with the id '{}'",
                    other.name,
                    batch.name,
                    batch.job_id()
                ),
            ));
        }
        batches.push(batch);
    }

    for (index, batch) in batches.iter().enumerate() {
        if tasks.iter().any(|task| task.id == batch.name) {
            return Err(error(
                pipeline_name,
                &format!(
                    "job '{}' has the name of a task, so `needs` could not tell them apart; rename the job",
                    batch.name
                ),
            ));
        }
        for member in &batch.members {
            let owner = batches
                .iter()
                .enumerate()
                .find(|(other, b)| *other != index && b.members.iter().any(|m| m.id == member.id));
            if let Some((_, owner)) = owner {
                return Err(error(
                    pipeline_name,
                    &format!(
                        "lists task '{}' in jobs '{}' and '{}'; a task runs in one job",
                        member.id, batch.name, owner.name
                    ),
                ));
            }
        }
    }
    Ok(batches)
}

fn resolve_batch(
    request: &BatchRequest<'_>,
    job: &PipelineJob,
    alone: &HashSet<&str>,
) -> Result<ResolvedBatch> {
    let (pipeline_name, tasks) = (request.pipeline_name, request.tasks);
    let name = job.name.as_str();
    if name.is_empty() {
        return Err(error(
            pipeline_name,
            "has a job without a name: declare it under the pipeline's `jobs` and list it from there",
        ));
    }
    let mut listed: Vec<&Task> = Vec::new();
    for member in &job.tasks {
        let wanted = member.task_name();
        let prefix = format!("{wanted}.");
        let found: Vec<&Task> = match tasks.iter().find(|task| task.id == wanted) {
            Some(task) => vec![task],
            None => tasks
                .iter()
                .filter(|task| task.phase.is_none() && task.id.starts_with(&prefix))
                .collect(),
        };
        if found.is_empty() {
            return Err(error(
                pipeline_name,
                &format!("job '{name}' lists task '{wanted}', which the workflow does not run"),
            ));
        }
        for task in found {
            if alone.contains(task.id.as_str()) {
                return Err(error(
                    pipeline_name,
                    &format!(
                        "lists task '{}' on its own and in job '{name}'; a task runs in one job",
                        task.id
                    ),
                ));
            }
            if !listed.iter().any(|known| known.id == task.id) {
                listed.push(task);
            }
        }
    }
    if listed.is_empty() {
        return Err(error(
            pipeline_name,
            &format!("job '{name}' lists no tasks"),
        ));
    }
    for member in &listed {
        check_member(pipeline_name, name, member)?;
    }
    let token = common_token(pipeline_name, name, &listed)?;
    let members = in_dependency_order(&listed);

    let mut task = super::matrix::synthetic_task_base(name);
    task.github_job = Some(TaskGitHubJobConfig {
        runner: job.runner.clone(),
        timeout_minutes: job.timeout_minutes,
        token,
        ..TaskGitHubJobConfig::default()
    });
    Ok(ResolvedBatch {
        name: name.to_string(),
        task,
        members,
    })
}

/// A member runs as a step of a job it shares, so whatever needs a job of its
/// own cannot be a member.
fn check_member(pipeline_name: &str, job: &str, member: &Task) -> Result<()> {
    let id = &member.id;
    let refuse = |why: &str| {
        Err(error(
            pipeline_name,
            &format!("job '{job}' lists task '{id}', which {why}"),
        ))
    };
    if member.matrix.is_some() {
        return refuse("is a matrix task, whose jobs each run one task");
    }
    if !member.artifact_downloads.is_empty() {
        return refuse("downloads artifacts, which a job of its own does");
    }
    if member.deployment || member.manual_approval {
        return refuse("is a deployment or needs approval, which a job of its own has");
    }
    if member.github_execution == Some(cuenv_core::ci::TaskGitHubExecution::Direct)
        || member
            .command
            .first()
            .is_some_and(|command| command == "nix")
    {
        return refuse(
            "runs without cuenv, in a job that does not set cuenv up, so it cannot share one \
             with tasks that run through cuenv",
        );
    }
    let Some(config) = &member.github_job else {
        return Ok(());
    };
    let own = TaskGitHubJobConfig {
        token: config.token,
        ..TaskGitHubJobConfig::default()
    };
    if *config == own {
        return Ok(());
    }
    refuse(
        "sets `ci.github` options of a job (runner, timeout, environment, container, steps and \
         the like); a job takes its own `runner` and `timeoutMinutes`, and the others cannot be \
         shared. Only `ci.github.token` and the permissions are taken from the members",
    )
}

/// `ci.github.token` is one setting for the job's steps, so the members must
/// agree on it.
fn common_token(pipeline_name: &str, job: &str, members: &[&Task]) -> Result<Option<bool>> {
    let mut token: Option<Option<bool>> = None;
    for member in members {
        let own = member.github_job.as_ref().and_then(|config| config.token);
        match token {
            None => token = Some(own),
            Some(known) if known == own => {}
            Some(_) => {
                return Err(error(
                    pipeline_name,
                    &format!(
                        "job '{job}' lists tasks that differ on `ci.github.token`; the steps of a \
                         job share the token, so set it alike"
                    ),
                ));
            }
        }
    }
    Ok(token.flatten())
}

/// The members, each after the members it depends on, otherwise in the order
/// they were listed.
fn in_dependency_order(members: &[&Task]) -> Vec<Task> {
    let ids: HashSet<&str> = members.iter().map(|m| m.id.as_str()).collect();
    let mut done: Vec<&Task> = Vec::with_capacity(members.len());
    while done.len() < members.len() {
        let before = done.len();
        for member in members {
            if done.iter().any(|d| d.id == member.id) {
                continue;
            }
            let ready = member.depends_on.iter().all(|dependency| {
                !ids.contains(dependency.as_str()) || done.iter().any(|d| d.id == *dependency)
            });
            if ready {
                done.push(member);
            }
        }
        if done.len() == before {
            // A cycle among the members: the IR validation names it.
            let rest: Vec<&Task> = members
                .iter()
                .copied()
                .filter(|m| done.iter().all(|d| d.id != m.id))
                .collect();
            done.extend(rest);
        }
    }
    done.into_iter().cloned().collect()
}

/// The job each member task runs in, by the task's id.
pub(super) fn member_jobs(batches: &[ResolvedBatch]) -> HashMap<String, String> {
    batches
        .iter()
        .flat_map(|batch| {
            batch
                .members
                .iter()
                .map(|member| (member.id.clone(), batch.job_id()))
        })
        .collect()
}

fn error(pipeline_name: &str, message: &str) -> cuenv_core::Error {
    cuenv_core::Error::configuration(format!("pipeline '{pipeline_name}' {message}"))
}

/// Where a job is built into a workflow's jobs.
pub(super) struct BatchJobInput<'input> {
    pub(super) ctx: &'input PipelineContext,
    pub(super) ir: &'input cuenv_ci::ir::IntermediateRepresentation,
    pub(super) emitter: &'input cuenv_github::workflow::GitHubActionsEmitter,
    pub(super) cuenv_setup: cuenv_github::workflow::CuenvSetup,
}

impl BatchJobInput<'_> {
    /// Build the job of the batch that `task_id` is a member of, if it has
    /// not been built yet. Returns whether the task is a member, so that the
    /// caller does not build a job for it.
    pub(super) fn insert(
        &self,
        jobs: &mut IndexMap<String, Job>,
        bootstrap_consumers: &mut HashSet<String>,
        task_id: &str,
    ) -> bool {
        let Some(batch) = self.ctx.batch_of(task_id) else {
            return false;
        };
        let id = batch.job_id();
        if jobs.contains_key(&id) {
            return true;
        }
        let options = implementation::simple_job_options(self.ctx, &batch.task, self.cuenv_setup)
            .with_members(&batch.members);
        let mut job = self
            .emitter
            .build_simple_job(&batch.task, self.ir, &options);
        job.needs = batch.needs();
        if implementation::consumes_cuenv_bootstrap(
            self.cuenv_setup,
            cuenv_github::workflow::TaskExecution::Orchestrated,
        ) {
            bootstrap_consumers.insert(id.clone());
        }
        jobs.insert(id, job);
        true
    }
}

/// Point every `needs` on a member at the job that runs it, and refuse a
/// workflow in which batching made jobs wait for each other.
///
/// # Errors
///
/// A configuration error names the jobs that wait on each other.
pub(super) fn redirect_needs(
    pipeline_name: &str,
    jobs: &mut IndexMap<String, Job>,
    batches: &[ResolvedBatch],
) -> Result<()> {
    if batches.is_empty() {
        return Ok(());
    }
    let job_of: HashMap<String, String> = member_jobs(batches)
        .into_iter()
        .map(|(task, job)| (job_id(&task), job))
        .collect();
    for (id, job) in jobs.iter_mut() {
        let mut needs: Vec<String> = Vec::with_capacity(job.needs.len());
        for need in std::mem::take(&mut job.needs) {
            let need = job_of.get(&need).cloned().unwrap_or(need);
            if need != *id && !needs.contains(&need) {
                needs.push(need);
            }
        }
        job.needs = needs;
    }
    reject_cycle(pipeline_name, jobs, batches)
}

fn reject_cycle(
    pipeline_name: &str,
    jobs: &IndexMap<String, Job>,
    batches: &[ResolvedBatch],
) -> Result<()> {
    let graph: BTreeMap<&str, Vec<&str>> = jobs
        .iter()
        .map(|(id, job)| {
            (
                id.as_str(),
                job.needs
                    .iter()
                    .filter(|need| jobs.contains_key(*need))
                    .map(String::as_str)
                    .collect(),
            )
        })
        .collect();
    let mut search = CycleSearch {
        graph: &graph,
        state: HashMap::new(),
        path: Vec::new(),
    };
    for start in graph.keys() {
        if let Some(cycle) = search.visit(start) {
            let batch = batches
                .iter()
                .find(|batch| cycle.contains(&batch.job_id().as_str()))
                .map_or("a job", |batch| batch.name.as_str());
            return Err(error(
                pipeline_name,
                &format!(
                    "cannot run '{batch}' as one job: its tasks make jobs wait for each other ({}). \
                     A task outside the job depends on one of its tasks while another of its tasks \
                     depends on that task; move one of them out of the job",
                    cycle.join(" -> ")
                ),
            ));
        }
    }
    Ok(())
}

/// Depth-first search for a job that waits on itself.
struct CycleSearch<'graph> {
    graph: &'graph BTreeMap<&'graph str, Vec<&'graph str>>,
    /// `false` for a job being visited, `true` for one that is done.
    state: HashMap<&'graph str, bool>,
    path: Vec<&'graph str>,
}

impl<'graph> CycleSearch<'graph> {
    fn visit(&mut self, node: &'graph str) -> Option<Vec<&'graph str>> {
        match self.state.get(node) {
            Some(true) => return None,
            Some(false) => {
                let from = self.path.iter().position(|visited| *visited == node)?;
                let mut cycle = self.path[from..].to_vec();
                cycle.push(node);
                return Some(cycle);
            }
            None => {}
        }
        self.state.insert(node, false);
        self.path.push(node);
        for next in self.graph.get(node).into_iter().flatten() {
            if let Some(cycle) = self.visit(next) {
                return Some(cycle);
            }
        }
        self.path.pop();
        self.state.insert(node, true);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::sync::functions::github::implementation::emit_standard_workflow;
    use serde_json::json;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn task(id: &str, depends_on: &[&str]) -> Task {
        let mut task = super::super::matrix::synthetic_task_base(id);
        task.command = vec!["cargo".into(), "run".into(), id.into()];
        task.depends_on = depends_on.iter().map(|d| (*d).to_string()).collect();
        task
    }

    fn reference(name: &str) -> serde_json::Value {
        json!({"_name": name})
    }

    fn job(name: &str, members: &[&str]) -> serde_json::Value {
        json!({
            "type": "job",
            "_name": name,
            "tasks": members.iter().map(|m| reference(m)).collect::<Vec<_>>(),
        })
    }

    fn pipeline(entries: &[serde_json::Value]) -> Pipeline {
        serde_json::from_value(json!({"mode": "expanded", "tasks": entries}))
            .expect("pipeline deserializes")
    }

    fn context(pipeline: &Pipeline, tasks: Vec<Task>) -> Result<PipelineContext> {
        let batches = resolve_batches(&BatchRequest {
            pipeline_name: "check",
            pipeline,
            is_release: false,
            tasks: &tasks,
        })?;
        Ok(PipelineContext {
            is_release: false,
            cuenv_source: cuenv_manifest::config::CuenvSource::Release,
            mode: PipelineMode::Expanded,
            github_config: cuenv_github::config::GitHubConfig::default(),
            trigger: cuenv_ci::ir::TriggerCondition::default(),
            concurrency: None,
            gate: pipeline.gate.clone(),
            changes: pipeline.changes.clone(),
            project_name: Some("test".to_string()),
            project_path: None,
            environment: None,
            runtimes: vec![],
            tasks,
            pipeline_tasks: pipeline.flat_tasks().into_owned(),
            batches,
            remote_cache: None,
        })
    }

    fn standard_tasks() -> Vec<Task> {
        vec![
            task("fmt", &[]),
            task("lint", &["fmt"]),
            task("test", &["lint"]),
        ]
    }

    fn error_of(pipeline: &Pipeline, tasks: Vec<Task>) -> String {
        context(pipeline, tasks)
            .and_then(|ctx| emit_standard_workflow("check", &ctx))
            .expect_err("the pipeline is refused")
            .to_string()
    }

    #[test]
    fn a_job_is_told_from_a_task_in_the_task_list() {
        let parsed = pipeline(&[job("quick", &["fmt", "lint"]), reference("test")]);
        assert_eq!(parsed.jobs().count(), 1);
        let names: Vec<_> = parsed
            .flat_tasks()
            .iter()
            .map(|entry| entry.task_name().to_string())
            .collect();
        assert_eq!(names, ["fmt", "lint", "test"]);
        assert_eq!(parsed.tasks[0].task_name(), "quick");
    }

    #[test]
    fn a_job_runs_its_members_as_steps_of_one_job() -> TestResult {
        let mut tasks = standard_tasks();
        tasks.push(task("docs", &[]));
        // Listed against their order: the job still runs `fmt` first.
        let parsed = pipeline(&[job("quick", &["lint", "fmt"]), reference("test")]);
        let ctx = context(&parsed, tasks)?;
        let workflows = emit_standard_workflow("check", &ctx)?;
        let yaml: serde_yaml::Value = serde_yaml::from_str(&workflows[0].1)?;
        let jobs = yaml["jobs"].as_mapping().ok_or("no jobs")?;

        assert!(jobs.get("fmt").is_none() && jobs.get("lint").is_none());
        let quick = &yaml["jobs"]["quick"];
        let runs: Vec<_> = quick["steps"]
            .as_sequence()
            .ok_or("no steps")?
            .iter()
            .filter_map(|step| step["run"].as_str())
            .filter(|run| run.starts_with("cuenv task"))
            .collect();
        assert_eq!(
            runs,
            [
                "cuenv task fmt --skip-dependencies",
                "cuenv task lint --skip-dependencies"
            ]
        );
        let steps = quick["steps"].as_sequence().ok_or("no steps")?;
        let fmt = steps.iter().find(|s| s["id"] == "fmt").ok_or("no fmt")?;
        let lint = steps.iter().find(|s| s["id"] == "lint").ok_or("no lint")?;
        assert_eq!(fmt["if"].as_str(), Some("${{ !cancelled() }}"));
        assert_eq!(
            lint["if"].as_str(),
            Some("${{ !cancelled() && steps.fmt.outcome != 'failure' }}")
        );
        // A task that depends on a member waits for the job.
        let needs: Vec<_> = yaml["jobs"]["test"]["needs"]
            .as_sequence()
            .ok_or("no needs")?
            .iter()
            .filter_map(serde_yaml::Value::as_str)
            .collect();
        assert_eq!(needs, ["quick"]);
        // A task outside the job is unchanged, and the job sits first.
        assert_eq!(jobs.keys().next().and_then(|k| k.as_str()), Some("quick"));
        Ok(())
    }

    #[test]
    fn a_job_takes_its_runner_and_timeout() -> TestResult {
        let mut entry = job("quick", &["fmt"]);
        entry["runner"] = json!("big-runner");
        entry["timeoutMinutes"] = json!(7);
        let parsed = pipeline(&[entry, reference("lint"), reference("test")]);
        let ctx = context(&parsed, standard_tasks())?;
        let yaml: serde_yaml::Value =
            serde_yaml::from_str(&emit_standard_workflow("check", &ctx)?[0].1)?;
        assert_eq!(
            yaml["jobs"]["quick"]["runs-on"].as_str(),
            Some("big-runner")
        );
        assert_eq!(yaml["jobs"]["quick"]["timeout-minutes"].as_u64(), Some(7));
        assert_eq!(yaml["jobs"]["quick"]["name"].as_str(), Some("quick"));
        Ok(())
    }

    #[test]
    fn a_group_stands_for_its_tasks() -> TestResult {
        let tasks = vec![
            task("check.fmt", &[]),
            task("check.lint", &["check.fmt"]),
            task("test", &["check.lint"]),
        ];
        let parsed = pipeline(&[job("quick", &["check"]), reference("test")]);
        let ctx = context(&parsed, tasks)?;
        let batch = ctx.batch_of("check.lint").ok_or("not a member")?;
        let ids: Vec<_> = batch.members.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["check.fmt", "check.lint"]);
        Ok(())
    }

    #[test]
    fn a_task_cannot_be_in_a_job_and_listed_alone() {
        let parsed = pipeline(&[job("quick", &["fmt"]), reference("fmt")]);
        let message = error_of(&parsed, standard_tasks());
        assert!(
            message.contains("lists task 'fmt' on its own and in job 'quick'"),
            "{message}"
        );
    }

    #[test]
    fn a_task_cannot_be_in_two_jobs() {
        let parsed = pipeline(&[job("one", &["fmt"]), job("two", &["fmt", "lint"])]);
        let message = error_of(&parsed, standard_tasks());
        assert!(message.contains("in jobs 'one' and 'two'"), "{message}");
    }

    #[test]
    fn a_member_must_be_a_task_of_the_workflow() {
        let parsed = pipeline(&[job("quick", &["fmt", "ghost"])]);
        let message = error_of(&parsed, standard_tasks());
        assert!(message.contains("task 'ghost', which the workflow does not run"));
    }

    #[test]
    fn jobs_need_an_expanded_pipeline() -> TestResult {
        let mut parsed = pipeline(&[job("quick", &["fmt"])]);
        parsed.mode = PipelineMode::Thin;
        let message = context(&parsed, standard_tasks())
            .err()
            .ok_or("accepted")?
            .to_string();
        assert!(message.contains("mode: \"expanded\""), "{message}");
        Ok(())
    }

    #[test]
    fn a_member_that_needs_a_job_of_its_own_is_refused() {
        let mut runner = task("fmt", &[]);
        runner.github_job = Some(TaskGitHubJobConfig {
            runner: Some(cuenv_core::ci::StringOrVec::String("big".into())),
            ..TaskGitHubJobConfig::default()
        });
        let mut direct = task("lint", &[]);
        direct.command = vec!["nix".into(), "build".into()];
        for (member, why) in [
            (runner, "sets `ci.github` options of a job"),
            (direct, "runs without cuenv"),
        ] {
            let id = member.id.clone();
            let parsed = pipeline(&[job("quick", &[id.as_str()])]);
            let message = error_of(&parsed, vec![member]);
            assert!(message.contains(why), "{message}");
            assert!(message.contains(&format!("task '{id}'")), "{message}");
        }
    }

    #[test]
    fn members_must_agree_on_the_token() {
        let mut off = task("fmt", &[]);
        off.github_job = Some(TaskGitHubJobConfig {
            token: Some(false),
            ..TaskGitHubJobConfig::default()
        });
        let parsed = pipeline(&[job("quick", &["fmt", "lint"])]);
        let message = error_of(&parsed, vec![off, task("lint", &[])]);
        assert!(message.contains("differ on `ci.github.token`"), "{message}");
    }

    /// What GitHub knows when it evaluates an `if`.
    struct Known<'known> {
        outcomes: &'known HashMap<String, &'static str>,
        lanes: &'known HashMap<String, bool>,
    }

    impl Known<'_> {
        /// The `if` expressions cuenv emits: `!cancelled()`, comparisons of a
        /// step outcome or a lane output, `&&`, `||` and parentheses.
        fn holds(&self, condition: &str) -> bool {
            let condition = condition.trim();
            let condition = condition
                .strip_prefix("${{")
                .and_then(|inner| inner.strip_suffix("}}"))
                .unwrap_or(condition);
            self.any_of(condition.trim())
        }

        fn any_of(&self, expression: &str) -> bool {
            Self::split(expression, "||")
                .iter()
                .any(|part| self.all_of(part))
        }

        fn all_of(&self, expression: &str) -> bool {
            Self::split(expression, "&&")
                .iter()
                .all(|part| self.atom(part.trim()))
        }

        fn atom(&self, atom: &str) -> bool {
            if let Some(inner) = atom.strip_prefix('(').and_then(|a| a.strip_suffix(')')) {
                return self.any_of(inner);
            }
            if atom == "!cancelled()" {
                return true;
            }
            let (left, equal, right) = if let Some((l, r)) = atom.split_once(" != ") {
                (l, false, r)
            } else if let Some((l, r)) = atom.split_once(" == ") {
                (l, true, r)
            } else {
                panic!("an expression the test does not know: {atom}");
            };
            let right = right.trim_matches('\'');
            let left = if let Some(step) = left
                .strip_prefix("steps.")
                .and_then(|l| l.strip_suffix(".outcome"))
            {
                self.outcomes
                    .get(step)
                    .copied()
                    .unwrap_or("skipped")
                    .to_string()
            } else if let Some(lane) = left.strip_prefix("needs.changes.outputs.") {
                self.lanes[lane].to_string()
            } else {
                panic!("an expression the test does not know: {atom}");
            };
            (left == right) == equal
        }

        /// Split at a top-level operator, outside parentheses.
        fn split<'a>(expression: &'a str, operator: &str) -> Vec<&'a str> {
            let mut parts = Vec::new();
            let (mut depth, mut start) = (0_i32, 0);
            let bytes = expression.as_bytes();
            let mut at = 0;
            while at < bytes.len() {
                match bytes[at] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ if depth == 0 && expression[at..].starts_with(operator) => {
                        parts.push(&expression[start..at]);
                        start = at + operator.len();
                        at += operator.len() - 1;
                    }
                    _ => {}
                }
                at += 1;
            }
            parts.push(&expression[start..]);
            parts
        }
    }

    /// Run the steps of a job the way GitHub decides them: what each member
    /// step ends as, given which of them fail, and whether the job fails.
    fn run_job(
        job: &serde_yaml::Value,
        failing: &[&str],
        lanes: &HashMap<String, bool>,
    ) -> (Vec<(String, &'static str)>, bool) {
        let mut outcomes: HashMap<String, &'static str> = HashMap::new();
        let mut order = Vec::new();
        for step in job["steps"].as_sequence().expect("steps") {
            let Some(id) = step["id"].as_str() else {
                continue;
            };
            let known = Known {
                outcomes: &outcomes,
                lanes,
            };
            let runs = step["if"]
                .as_str()
                .is_none_or(|condition| known.holds(condition));
            let outcome = match (runs, failing.contains(&id)) {
                (false, _) => "skipped",
                (true, true) => "failure",
                (true, false) => "success",
            };
            outcomes.insert(id.to_string(), outcome);
            order.push((id.to_string(), outcome));
        }
        let failed = order.iter().any(|(_, outcome)| *outcome == "failure");
        (order, failed)
    }

    fn emitted_job(parsed: &Pipeline, tasks: Vec<Task>) -> TestResult2 {
        let ctx = context(parsed, tasks)?;
        let workflows = emit_standard_workflow("check", &ctx)?;
        Ok(serde_yaml::from_str(&workflows[0].1)?)
    }

    type TestResult2 = std::result::Result<serde_yaml::Value, Box<dyn std::error::Error>>;

    fn outcome(order: &[(String, &'static str)], id: &str) -> &'static str {
        order
            .iter()
            .find(|(step, _)| step == id)
            .map_or("missing", |(_, outcome)| outcome)
    }

    #[test]
    fn a_failed_member_does_not_hide_the_results_of_the_others() -> TestResult {
        // `lint` needs `fmt`; `docs` needs nothing.
        let tasks = vec![task("fmt", &[]), task("lint", &["fmt"]), task("docs", &[])];
        let parsed = pipeline(&[job("quick", &["fmt", "lint", "docs"])]);
        let yaml = emitted_job(&parsed, tasks)?;
        let job = &yaml["jobs"]["quick"];
        let no_lanes = HashMap::new();

        let (steps, failed) = run_job(job, &["docs"], &no_lanes);
        assert_eq!(
            [
                outcome(&steps, "fmt"),
                outcome(&steps, "lint"),
                outcome(&steps, "docs")
            ],
            ["success", "success", "failure"],
            "members after a failure still run and report"
        );
        assert!(failed, "the job fails when a member does");

        let (steps, failed) = run_job(job, &[], &no_lanes);
        assert!(steps.iter().all(|(_, outcome)| *outcome == "success"));
        assert!(!failed);
        Ok(())
    }

    #[test]
    fn a_member_whose_dependency_failed_in_the_job_does_not_run() -> TestResult {
        // A chain: `--skip-dependencies` would not stop `test` after `fmt` failed.
        let tasks = vec![
            task("fmt", &[]),
            task("lint", &["fmt"]),
            task("unit", &["lint"]),
        ];
        let parsed = pipeline(&[job("quick", &["fmt", "lint", "unit"])]);
        let yaml = emitted_job(&parsed, tasks)?;
        let job = &yaml["jobs"]["quick"];

        let (steps, failed) = run_job(job, &["fmt"], &HashMap::new());
        assert_eq!(
            [
                outcome(&steps, "fmt"),
                outcome(&steps, "lint"),
                outcome(&steps, "unit")
            ],
            ["failure", "skipped", "skipped"],
            "the dependents of a failed member are skipped, however far down"
        );
        assert!(failed);

        let (steps, _) = run_job(job, &["lint"], &HashMap::new());
        assert_eq!(
            [
                outcome(&steps, "fmt"),
                outcome(&steps, "lint"),
                outcome(&steps, "unit")
            ],
            ["success", "failure", "skipped"]
        );
        Ok(())
    }

    #[test]
    fn a_lane_guards_the_steps_of_its_members_and_unaffected_members_are_skipped() -> TestResult {
        let tasks = vec![
            task("fmt", &[]),
            task("lint", &["fmt"]),
            task("test", &["lint"]),
        ];
        let mut parsed = pipeline(&[job("quick", &["fmt", "lint"]), reference("test")]);
        parsed.changes = Some(serde_json::from_value(json!({
            "lanes": {"rust": {"tasks": ["fmt"]}, "web": {"tasks": ["lint"]}}
        }))?);
        let yaml = emitted_job(&parsed, tasks)?;
        let job = &yaml["jobs"]["quick"];
        let needs: Vec<_> = job["needs"]
            .as_sequence()
            .ok_or("no needs")?
            .iter()
            .filter_map(serde_yaml::Value::as_str)
            .collect();
        assert_eq!(needs, ["changes"]);

        let lanes =
            |rust, web| HashMap::from([("rust".to_string(), rust), ("web".to_string(), web)]);
        let job_runs = |lanes: &HashMap<String, bool>| {
            let outcomes = HashMap::new();
            let known = Known {
                outcomes: &outcomes,
                lanes,
            };
            job["if"]
                .as_str()
                .is_none_or(|condition| known.holds(condition))
        };

        // Only `lint` is affected: `fmt` is skipped, and `lint` still runs,
        // because a skipped dependency is not a failed one.
        let only_web = lanes(false, true);
        assert!(job_runs(&only_web));
        let (steps, failed) = run_job(job, &[], &only_web);
        assert_eq!(
            [outcome(&steps, "fmt"), outcome(&steps, "lint")],
            ["skipped", "success"]
        );
        assert!(!failed);

        // Only `fmt`: `lint` is skipped.
        let (steps, _) = run_job(job, &[], &lanes(true, false));
        assert_eq!(
            [outcome(&steps, "fmt"), outcome(&steps, "lint")],
            ["success", "skipped"]
        );

        // Neither: the whole job is skipped.
        assert!(!job_runs(&lanes(false, false)));
        Ok(())
    }

    #[test]
    fn a_workflow_of_a_job_per_task_gets_its_change_detection_and_gate() -> TestResult {
        // The standard emitter used to drop `changes` and `gate`.
        let tasks = vec![task("fmt", &[]), task("lint", &["fmt"])];
        let mut parsed = pipeline(&[reference("fmt"), reference("lint")]);
        parsed.changes = Some(serde_json::from_value(json!({
            "lanes": {"rust": {"tasks": ["fmt", "lint"]}}
        }))?);
        parsed.gate = Some(serde_json::from_value(json!({"name": "ci-ok"}))?);
        let yaml = emitted_job(&parsed, tasks)?;
        let jobs = yaml["jobs"].as_mapping().ok_or("no jobs")?;
        for id in ["changes", "ci-ok", "fmt", "lint"] {
            assert!(jobs.contains_key(id), "no job {id}");
        }
        assert_eq!(
            yaml["jobs"]["fmt"]["if"].as_str(),
            Some("needs.changes.outputs.rust == 'true'")
        );
        Ok(())
    }

    #[test]
    fn a_lane_that_lists_the_job_guards_the_job() -> TestResult {
        let tasks = vec![
            task("fmt", &[]),
            task("lint", &["fmt"]),
            task("test", &["lint"]),
        ];
        let mut parsed = pipeline(&[job("quick", &["fmt", "lint"]), reference("test")]);
        parsed.changes = Some(serde_json::from_value(json!({
            "lanes": {"rust": {"tasks": ["quick", "test"]}}
        }))?);
        let yaml = emitted_job(&parsed, tasks)?;
        assert_eq!(
            yaml["jobs"]["quick"]["if"].as_str(),
            Some("needs.changes.outputs.rust == 'true'")
        );
        Ok(())
    }

    #[test]
    fn a_job_that_waits_for_a_task_that_waits_for_it_is_refused() {
        // `quick` holds fmt and test; lint sits between them.
        let parsed = pipeline(&[job("quick", &["fmt", "test"]), reference("lint")]);
        let message = error_of(&parsed, standard_tasks());
        assert!(
            message.contains("cannot run 'quick' as one job"),
            "{message}"
        );
        assert!(
            message.contains("quick") && message.contains("lint"),
            "{message}"
        );
    }
}
