//! End-to-end tests of `cuenv migrate env` on small modules.
//!
//! The fixtures are written in the old form as plain CUE, so they do not
//! depend on the schema of any cuenv release.

use super::*;
use std::path::PathBuf;

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root exists")
}

fn module(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary directory");
    std::fs::create_dir_all(dir.path().join("cue.mod")).expect("cue.mod");
    std::fs::write(
        dir.path().join("cue.mod/module.cue"),
        "module: \"example.com/migrate\"\nlanguage: version: \"v0.18.0\"\n",
    )
    .expect("module.cue");
    for (path, text) in files {
        let target = dir.path().join(path);
        std::fs::create_dir_all(target.parent().expect("a parent")).expect("a directory");
        std::fs::write(target, text).expect("a file");
    }
    dir
}

fn run(dir: &tempfile::TempDir, dry_run: DryRun) -> MigrateEnvOutcome {
    execute_migrate_env(&MigrateEnvOptions {
        path: dir.path().to_path_buf(),
        package: "cuenv".to_string(),
        dry_run,
        schema: Some(repository_root()),
    })
    .expect("the command runs")
}

const OLD_PROJECT: &str = r#"package cuenv

name: "app"

env: {
	LOG: "info"
	environment: production: LOG: "warn"
	DEPLOY_TOKEN: {
		value: "secret"
		policies: [{allowTasks: ["deploy"]}]
	}
}

tasks: {
	build: {command: "make", args: ["build"]}
	deploy: {command: "make", args: ["deploy"]}
}
"#;

#[test]
fn a_dry_run_shows_the_change_and_writes_nothing() {
    let dir = module(&[("env.cue", OLD_PROJECT)]);
    let outcome = run(&dir, DryRun::Yes);
    assert!(!outcome.incomplete, "{}", outcome.report);
    assert!(
        outcome.report.contains("would rewrite 1 file(s)"),
        "{}",
        outcome.report
    );
    assert!(outcome.report.contains("+vars: {"), "{}", outcome.report);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env.cue")).expect("readable"),
        OLD_PROJECT
    );
}

#[test]
fn writing_rewrites_the_project_and_keeps_who_receives_what() {
    let dir = module(&[("env.cue", OLD_PROJECT)]);
    let outcome = run(&dir, DryRun::No);
    assert!(!outcome.incomplete, "{}", outcome.report);
    assert!(
        outcome.report.contains("verified: 3 consumers of 1 projects receive the same variables with the same values as before"),
        "{}",
        outcome.report
    );
    let text = std::fs::read_to_string(dir.path().join("env.cue")).expect("readable");
    assert!(
        text.contains("import \"github.com/cuenv/cuenv/schema\""),
        "{text}"
    );
    assert!(text.contains("LOG: schema.#Scoped & {"), "{text}");
    assert!(text.contains("environments: {production: {}}"), "{text}");
    // The policy let only `deploy` receive the token.
    let pulls = text
        .split("// Written by")
        .nth(1)
        .expect("the pulls are written");
    let block = |task: &str| {
        pulls
            .split(&format!("{task}: env: {{"))
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .unwrap_or_default()
            .to_string()
    };
    let build = block("build");
    assert!(build.contains("LOG: vars.LOG"), "{text}");
    assert!(!build.contains("DEPLOY_TOKEN"), "{text}");
    assert!(
        block("deploy").contains("DEPLOY_TOKEN: vars.DEPLOY_TOKEN"),
        "{text}"
    );
    assert!(!text.contains("policies"), "{text}");
}

const INFRASTRUCTURE_LIMITED: &str = r#"package cuenv

name: "infra"

env: {
	CLOUDFLARE_ACCOUNT_ID: "abc"
	APPLY_TOKEN: {
		value: "secret"
		policies: [{allowInfrastructure: ["plan", "apply"]}]
	}
}

tasks: build: {command: "make"}
"#;

#[test]
fn an_infrastructure_limit_becomes_a_context_key_without_a_default() {
    let dir = module(&[("env.cue", INFRASTRUCTURE_LIMITED)]);
    let outcome = run(&dir, DryRun::No);
    assert!(!outcome.incomplete, "{}", outcome.report);
    assert!(
        outcome
            .report
            .contains("receive the same variables with the same values as before"),
        "{}",
        outcome.report
    );
    let text = std::fs::read_to_string(dir.path().join("env.cue")).expect("readable");
    assert!(text.contains("APPLY_TOKEN: schema.#Scoped & {"), "{text}");
    assert!(text.contains("infra_apply_plan: \"secret\""), "{text}");
    assert!(!text.contains("default: \"secret\""), "{text}");
    assert!(
        text.contains(
            "contexts: infra_apply_plan: schema.#When & {infrastructure: \"apply|plan\"}"
        ),
        "{text}"
    );
}

#[test]
fn an_infrastructure_limit_that_cannot_be_kept_is_not_migrated() {
    let source = "package cuenv\n\nname: \"infra\"\n\nenv: TOKEN: {\n\tvalue: \"secret\"\n\tpolicies: [{allowInfrastructure: [\"plan\"], allowTasks: [\"build\"]}]\n}\n\ntasks: build: {command: \"make\"}\n";
    let dir = module(&[("env.cue", source)]);
    let outcome = run(&dir, DryRun::No);
    assert!(outcome.incomplete);
    assert!(
        outcome.report.contains("NOT MIGRATED: env.cue:5:"),
        "{}",
        outcome.report
    );
    assert!(
        outcome
            .report
            .contains("limited to some infrastructure actions"),
        "{}",
        outcome.report
    );
}

#[test]
fn a_context_cell_limited_to_an_environment_is_not_migrated() {
    let source = "package cuenv\n\nname: \"app\"\n\ncontexts: workload: {exec: null}\n\nenv: {\n\tcontext: workload: environment: production: CLOUDFLARE_API_TOKEN: \"op://vault/token\"\n}\n\ntasks: build: {command: \"make\"}\n";
    let dir = module(&[("env.cue", source)]);
    let outcome = run(&dir, DryRun::No);
    assert!(outcome.incomplete);
    assert!(
        outcome.report.contains("NOT MIGRATED: env.cue:8:"),
        "{}",
        outcome.report
    );
    assert!(
        outcome.report.contains("`#When` has no `environment` fact"),
        "{}",
        outcome.report
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env.cue")).expect("env.cue"),
        source
    );
}

const INLINE_PIPELINE_TASK: &str = "package cuenv\n\nname: \"app\"\n\nenv: TOKEN: \"t\"\n\ntasks: deploy: {command: \"sh\", args: [\"-c\", \"deploy\"]}\n\nci: pipelines: default: {\n\ttasks: [{command: \"sh\", args: [\"-c\", \"deploy\"]}]\n}\n";

fn rerun(dir: &tempfile::TempDir) -> MigrateEnvOutcome {
    // The migrated module depends on the new schema, which a project gets from its dependency.
    let vendored = dir.path().join("cue.mod/pkg/github.com/cuenv/cuenv");
    verify::copy_cue_tree(&repository_root().join("schema"), &vendored.join("schema"))
        .expect("schema");
    execute_migrate_env(&MigrateEnvOptions {
        path: dir.path().to_path_buf(),
        package: "cuenv".to_string(),
        dry_run: DryRun::No,
        schema: None,
    })
    .expect("the command runs")
}

#[test]
fn an_inline_pipeline_task_that_lacks_a_variable_is_incomplete_and_the_rest_is_written() {
    let dir = module(&[("env.cue", INLINE_PIPELINE_TASK)]);
    let outcome = run(&dir, DryRun::No);
    assert!(outcome.incomplete);
    assert!(
        outcome.report.contains("INCOMPLETE: env.cue:9:"),
        "{}",
        outcome.report
    );
    assert!(
        outcome
            .report
            .contains("`ci.pipelines.default.tasks[0]` still needs TOKEN"),
        "{}",
        outcome.report
    );
    assert!(
        !outcome.report.contains("NOT MIGRATED"),
        "{}",
        outcome.report
    );
    let text = std::fs::read_to_string(dir.path().join("env.cue")).expect("env.cue");
    assert!(text.contains("TOKEN: vars.TOKEN"), "{text}");
    assert!(!text.contains("\nenv: TOKEN"), "{text}");
}

#[test]
fn a_rerun_checks_an_inline_task_against_its_twin_and_passes_once_it_pulls() {
    let dir = module(&[("env.cue", INLINE_PIPELINE_TASK)]);
    run(&dir, DryRun::No);
    // Nothing is left to rewrite, but the inline task still lacks what its twin pulls.
    let again = rerun(&dir);
    assert!(again.incomplete, "{}", again.report);
    assert!(
        again.report.contains("which its twin `tasks.deploy` pulls"),
        "{}",
        again.report
    );
    // The hand edit: the shared definition passes the pulls to the inline task.
    let path = dir.path().join("env.cue");
    let text = std::fs::read_to_string(&path).expect("env.cue");
    let edited = text.replace(
        "tasks: [{command: \"sh\", args: [\"-c\", \"deploy\"]}]",
        "tasks: [{command: \"sh\", args: [\"-c\", \"deploy\"], env: TOKEN: vars.TOKEN}]",
    );
    assert_ne!(text, edited);
    std::fs::write(&path, edited).expect("write");
    let done = rerun(&dir);
    assert!(!done.incomplete, "{}", done.report);
}

const CONTEXT_CELL_OUTSIDE_INFRASTRUCTURE: &str = r#"package cuenv

name: "app"

contexts: {
	workload: {infrastructure: null}
	plan: {infrastructure: "plan"}
}

env: context: {
	workload: environment: production: TOKEN: "workers"
	plan: TOKEN: "read-only"
}

infrastructure: {}

tasks: build: {command: "make"}
"#;

#[test]
fn a_context_active_outside_infrastructure_with_an_environment_splits_the_variable() {
    let dir = module(&[("env.cue", CONTEXT_CELL_OUTSIDE_INFRASTRUCTURE)]);
    let outcome = run(&dir, DryRun::No);
    assert!(!outcome.incomplete, "{}", outcome.report);
    assert!(
        outcome
            .report
            .contains("receive the same variables with the same values as before"),
        "{}",
        outcome.report
    );
    let text = std::fs::read_to_string(dir.path().join("env.cue")).expect("readable");
    assert!(
        text.contains("TOKEN_WORKLOAD: schema.#Scoped & {"),
        "{text}"
    );
    assert!(text.contains("production: \"workers\""), "{text}");
    assert!(text.contains("TOKEN: vars.TOKEN_WORKLOAD"), "{text}");
    assert!(text.contains("TOKEN: vars.TOKEN\n"), "{text}");
    assert!(
        outcome.report.contains("`TOKEN_WORKLOAD`"),
        "{}",
        outcome.report
    );
}

#[test]
fn a_split_needs_every_other_arm_to_be_an_infrastructure_context() {
    // A base value would be lost by the consumers that pull the second variable.
    let source = CONTEXT_CELL_OUTSIDE_INFRASTRUCTURE
        .replace("env: context: {", "env: TOKEN: \"base\"\nenv: context: {");
    let dir = module(&[("env.cue", &source)]);
    let outcome = run(&dir, DryRun::No);
    assert!(outcome.incomplete);
    assert!(
        outcome.report.contains("NOT MIGRATED: env.cue:"),
        "{}",
        outcome.report
    );
    assert!(
        outcome.report.contains("`#When` has no `environment` fact"),
        "{}",
        outcome.report
    );
}

#[test]
fn a_second_run_has_nothing_to_do() {
    let dir = module(&[("env.cue", OLD_PROJECT)]);
    run(&dir, DryRun::No);
    // The migrated module depends on the new schema, which a project gets from its dependency.
    let vendored = dir.path().join("cue.mod/pkg/github.com/cuenv/cuenv");
    verify::copy_cue_tree(&repository_root().join("schema"), &vendored.join("schema"))
        .expect("schema");
    let again = execute_migrate_env(&MigrateEnvOptions {
        path: dir.path().to_path_buf(),
        package: "cuenv".to_string(),
        dry_run: DryRun::No,
        schema: None,
    })
    .expect("the command runs");
    assert!(!again.incomplete, "{}", again.report);
    assert!(
        again.report.contains("would rewrite 0 file(s)")
            || again.report.contains("rewrote 0 file(s)"),
        "{}",
        again.report
    );
}

#[test]
fn what_cannot_be_rewritten_is_reported_with_file_and_line_and_nothing_is_written() {
    let source = "package cuenv\n\nname: \"app\"\n\n_shared: {A: \"1\"}\nenv: _shared\n\ntasks: build: {command: \"make\"}\n";
    let dir = module(&[("env.cue", source)]);
    let outcome = run(&dir, DryRun::No);
    assert!(outcome.incomplete);
    assert!(
        outcome.report.contains("NOT MIGRATED: env.cue:6:"),
        "{}",
        outcome.report
    );
    assert!(
        outcome.report.contains("nothing was written"),
        "{}",
        outcome.report
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("env.cue")).expect("readable"),
        source
    );
}

#[test]
fn references_to_the_old_env_are_pointed_at_vars() {
    let files = [(
        "env.cue",
        "package cuenv\n\nname: \"app\"\n\nenv: ACCOUNT: \"abc\"\n\n_account: env.ACCOUNT\n\ntasks: build: {command: \"make\", args: [_account]}\n",
    )];
    let dir = module(&files);
    let outcome = run(&dir, DryRun::No);
    assert!(!outcome.incomplete, "{}", outcome.report);
    let text = std::fs::read_to_string(dir.path().join("env.cue")).expect("readable");
    assert!(text.contains("_account: vars.ACCOUNT"), "{text}");
}

#[test]
fn an_ancestor_env_is_pulled_by_the_projects_below() {
    let dir = module(&[
        ("env.cue", "package cuenv\n\nenv: SHARED: \"yes\"\n"),
        (
            "child/env.cue",
            "package cuenv\n\nname: \"child\"\n\ntasks: build: {command: \"make\"}\n",
        ),
    ]);
    let outcome = run(&dir, DryRun::No);
    assert!(!outcome.incomplete, "{}", outcome.report);
    let child = std::fs::read_to_string(dir.path().join("child/env.cue")).expect("readable");
    assert!(child.contains("SHARED: vars.SHARED"), "{child}");
    let root = std::fs::read_to_string(dir.path().join("env.cue")).expect("readable");
    assert!(root.contains("vars: {"), "{root}");
}

#[test]
fn overlapping_edits_are_refused() {
    let edits = [
        Edit {
            start: 0,
            end: 5,
            text: String::new(),
        },
        Edit {
            start: 3,
            end: 8,
            text: String::new(),
        },
    ];
    assert!(apply_edits("0123456789", &edits).is_err());
}

#[test]
fn edits_apply_in_order_of_position() {
    let edits = [
        Edit {
            start: 6,
            end: 7,
            text: "X".to_string(),
        },
        Edit {
            start: 0,
            end: 0,
            text: ">".to_string(),
        },
    ];
    assert_eq!(
        apply_edits("0123456789", &edits).expect("applies"),
        ">012345X789"
    );
}

#[test]
fn the_dependency_on_cuenv_moves_to_the_1_0_module_path() {
    let dir = module(&[("env.cue", OLD_PROJECT)]);
    std::fs::write(
        dir.path().join("cue.mod/module.cue"),
        "module: \"example.com/migrate\"\nlanguage: version: \"v0.18.0\"\ndeps: \"github.com/cuenv/cuenv@v0\": v: \"v0.94.0\"\n",
    )
    .expect("module.cue");
    let dry = run(&dir, DryRun::Yes);
    assert!(
        dry.report.contains("would rewrite 2 file(s)"),
        "{}",
        dry.report
    );
    assert!(
        dry.report
            .contains("+deps: \"github.com/cuenv/cuenv@v1\": v: \"v1.0.0\""),
        "{}",
        dry.report
    );
    let written = run(&dir, DryRun::No);
    assert!(!written.incomplete, "{}", written.report);
    let module_text =
        std::fs::read_to_string(dir.path().join("cue.mod/module.cue")).expect("readable");
    assert!(
        module_text.contains("deps: \"github.com/cuenv/cuenv@v1\": v: \"v1.0.0\""),
        "{module_text}"
    );
    assert!(!module_text.contains("@v0"), "{module_text}");
}

#[test]
fn a_module_without_a_project_in_the_package_is_left_alone() {
    // The project files use another package than the one the run evaluates.
    let dir = module(&[(
        "env.cue",
        &OLD_PROJECT.replace("package cuenv", "package examples"),
    )]);
    let module_file = "module: \"example.com/migrate\"\nlanguage: version: \"v0.18.0\"\ndeps: \"github.com/cuenv/cuenv@v0\": v: \"v0.94.0\"\n";
    std::fs::write(dir.path().join("cue.mod/module.cue"), module_file).expect("module.cue");

    let outcome = run(&dir, DryRun::No);

    assert!(outcome.incomplete, "{}", outcome.report);
    assert!(outcome.report.contains("--package"), "{}", outcome.report);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cue.mod/module.cue")).expect("readable"),
        module_file,
        "the dependency must not move while no project was migrated"
    );
}

#[test]
fn an_environment_definition_becomes_an_open_struct_and_removed_ones_are_reported() {
    let dir = module(&[
        (
            "env.cue",
            "package cuenv\n\nname: \"app\"\n\ntasks: build: {command: \"make\"}\n",
        ),
        (
            "ci/shared.cue",
            "package shared\n\nimport \"github.com/cuenv/cuenv/schema\"\n\n#Scratch: schema.#Environment & {\n\tTMP: \"/tmp\"\n}\n\n#Gone: schema.#Policy & {allowTasks: [\"x\"]}\n",
        ),
    ]);
    let outcome = run(&dir, DryRun::Yes);
    assert!(outcome.incomplete, "{}", outcome.report);
    assert!(
        outcome
            .report
            .contains("NOT MIGRATED: ci/shared.cue:9: `schema.#Policy` is not in the 1.0 schema"),
        "{}",
        outcome.report
    );
    assert!(
        outcome.report.contains("nothing was written")
            || outcome.report.contains("would rewrite 0"),
        "{}",
        outcome.report
    );

    let dir = module(&[
        (
            "env.cue",
            "package cuenv\n\nname: \"app\"\n\ntasks: build: {command: \"make\"}\n",
        ),
        (
            "ci/shared.cue",
            "package shared\n\nimport \"github.com/cuenv/cuenv/schema\"\n\n#Scratch: schema.#Environment & {\n\tTMP: \"/tmp\"\n}\n",
        ),
    ]);
    let outcome = run(&dir, DryRun::Yes);
    assert!(!outcome.incomplete, "{}", outcome.report);
    assert!(
        outcome
            .report
            .contains("-#Scratch: schema.#Environment & {")
            && outcome.report.contains("+#Scratch: {\n+\t...\n"),
        "{}",
        outcome.report
    );
}

#[test]
fn a_module_that_lists_both_majors_is_migrated_and_repaired() {
    let dir = module(&[("env.cue", OLD_PROJECT)]);
    let module_file = "module: \"example.com/migrate\"\nlanguage: version: \"v0.18.0\"\ndeps: {\n\t\"github.com/cuenv/cuenv@v0\": {\n\t\tv: \"v0.94.0\"\n\t}\n\t\"github.com/cuenv/cuenv@v1\": {\n\t\tv: \"v1.0.0\"\n\t}\n}\n";
    std::fs::write(dir.path().join("cue.mod/module.cue"), module_file).expect("module.cue");
    let dry = run(&dir, DryRun::Yes);
    assert!(!dry.incomplete, "{}", dry.report);
    assert!(
        dry.report.contains("-\t\"github.com/cuenv/cuenv@v0\": {"),
        "{}",
        dry.report
    );
    assert!(dry.report.contains("+vars: {"), "{}", dry.report);
    // A dry run writes nothing.
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cue.mod/module.cue")).expect("readable"),
        module_file
    );
    let written = run(&dir, DryRun::No);
    assert!(!written.incomplete, "{}", written.report);
    let text = std::fs::read_to_string(dir.path().join("cue.mod/module.cue")).expect("readable");
    assert!(!text.contains("@v0"), "{text}");
    assert!(text.contains("@v1"), "{text}");
}

#[test]
fn a_module_that_embeds_a_file_migrates_and_verifies() {
    // The scratch copy the verification evaluates must hold the embedded file
    // itself: the evaluator refuses one that is a link out of the module.
    let project = format!(
        "@extern(embed)\n\n{OLD_PROJECT}\n_notes: string @embed(file=notes.txt, type=text)\n"
    );
    let dir = module(&[("env.cue", project.as_str()), ("notes.txt", "hello\n")]);
    let outcome = run(&dir, DryRun::No);
    assert!(!outcome.incomplete, "{}", outcome.report);
    assert!(outcome.report.contains("verified:"), "{}", outcome.report);
}
