//! `cuenv sync ci`, `cuenv sync rules` and `cuenv ci --export` keep what they
//! generate faithful to the configuration and local to what was asked for.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CUENV_BIN: &str = env!("CARGO_BIN_EXE_cuenv");

const HESTIA_WORKFLOW: &str = "cuenv-hestia-cache-gc.yml";

fn repo_root() -> TestResult<PathBuf> {
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

fn copy_cue_files(src: &Path, dst: &Path) -> TestResult {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let path = entry?.path();
        let Some(name) = path.file_name() else {
            continue;
        };
        if path.is_dir() {
            copy_cue_files(&path, &dst.join(name))?;
        } else if path.extension().is_some_and(|extension| extension == "cue") {
            fs::copy(&path, dst.join(name))?;
        }
    }
    Ok(())
}

/// A scratch git repository holding a CUE module with the cuenv schema.
fn module() -> TestResult<tempfile::TempDir> {
    let repo = repo_root()?;
    let temp = tempfile::Builder::new()
        .prefix("cuenv_sync_ci_generation_")
        .tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("cue.mod"))?;
    fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"github.com/cuenv/cuenv\"\nlanguage: {\n\tversion: \"v0.18.0\"\n}\n",
    )?;
    copy_cue_files(&repo.join("schema"), &root.join("schema"))?;
    copy_cue_files(
        &repo.join("contrib/contributors"),
        &root.join("contrib/contributors"),
    )?;
    gix::init(root)?;
    Ok(temp)
}

fn write(root: &Path, relative: &str, content: &str) -> TestResult {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

fn run(directory: &Path, args: &[&str]) -> TestResult<Output> {
    Ok(std::process::Command::new(CUENV_BIN)
        .args(args)
        .current_dir(directory)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .output()?)
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The error text on one line, without the diagnostic frame's wrapping.
fn flattened(text: &str) -> String {
    text.replace('│', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn succeeded(output: &Output) -> TestResult {
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("command failed: {}\n{}", stderr(output), stdout(output)).into())
    }
}

fn workflow_names(root: &Path) -> TestResult<Vec<String>> {
    let dir = root.join(".github/workflows");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<TestResult<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// The parts of a project `env.cue` a test varies.
struct ProjectFile<'part> {
    name: &'part str,
    runtime: &'part str,
    ci: &'part str,
    tasks: &'part str,
}

/// A project `env.cue` whose `ci` and `tasks` blocks are given.
fn project(file: &ProjectFile<'_>) -> String {
    let ProjectFile {
        name,
        runtime,
        ci,
        tasks,
    } = *file;
    format!(
        "package cuenv\n\nimport (\n\t\"github.com/cuenv/cuenv/schema\"\n\tc \"github.com/cuenv/cuenv/contrib/contributors\"\n)\n\nschema.#Project\n\nlet _t = tasks\n\nname: \"{name}\"\n\n{runtime}\n\n{ci}\n\ntasks: {{\n{tasks}\n}}\n"
    )
}

const ECHO_TASKS: &str =
    "\ttest: schema.#Task & {command: \"echo\", args: [\"test\"], inputs: [\"env.cue\"]}";

const NIX_RUNTIME: &str = "runtime: schema.#NixRuntime & {\n\tflake:  \".\"\n\toutput: \"devShells.x86_64-linux.default\"\n}";

#[test]
fn two_tasks_that_become_one_job_are_refused() -> TestResult {
    let temp = module()?;
    write(
        temp.path(),
        "env.cue",
        &project(&ProjectFile {
            name: "app",
            runtime: "",
            ci: "ci: {\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: default: {\n\t\tmode: \"expanded\"\n\t\ttasks: [_t.qa.test, _t.\"qa-test\"]\n\t\twhen: branch: \"main\"\n\t}\n}",
            tasks: "\tqa: test: schema.#Task & {command: \"echo\", args: [\"a\"], inputs: [\"env.cue\"]}\n\t\"qa-test\": schema.#Task & {command: \"echo\", args: [\"b\"], inputs: [\"env.cue\"]}",
        }),
    )?;
    let output = run(temp.path(), &["sync", "ci"])?;
    assert!(!output.status.success(), "{}", stdout(&output));
    let message = flattened(&stderr(&output));
    assert!(
        message.contains("'qa.test' and 'qa-test'") && message.contains("job 'qa-test'"),
        "the error names both tasks and the job: {message}"
    );
    assert_eq!(workflow_names(temp.path())?, Vec::<String>::new());
    Ok(())
}

#[test]
fn change_detection_and_the_gate_survive_in_an_expanded_workflow() -> TestResult {
    let temp = module()?;
    write(
        temp.path(),
        "env.cue",
        &project(&ProjectFile {
            name: "app",
            runtime: "",
            ci: "ci: {\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: default: {\n\t\tmode: \"expanded\"\n\t\ttasks: [_t.verify, _t.second]\n\t\tchanges: {job: \"changes\", lanes: src: tasks: [\"verify\"]}\n\t\tgate: {name: \"check-all\", required: [\"verify\"]}\n\t\twhen: branch: \"main\"\n\t}\n}",
            tasks: "\tverify: schema.#Task & {command: \"echo\", args: [\"a\"], inputs: [\"env.cue\"]}\n\tsecond: schema.#Task & {command: \"echo\", args: [\"b\"], inputs: [\"env.cue\"]}",
        }),
    )?;
    succeeded(&run(temp.path(), &["sync", "ci"])?)?;
    let yaml = fs::read_to_string(temp.path().join(".github/workflows/app-default.yml"))?;
    let workflow: serde_yaml::Value = serde_yaml::from_str(&yaml)?;
    let jobs = workflow
        .get("jobs")
        .and_then(serde_yaml::Value::as_mapping)
        .ok_or("workflow has no jobs")?;
    for job in ["changes", "verify", "second", "check-all"] {
        assert!(jobs.contains_key(job), "job {job} is missing:\n{yaml}");
    }
    assert!(
        yaml.contains("needs.changes.outputs.src == 'true'"),
        "the lane guards its task:\n{yaml}"
    );
    Ok(())
}

#[test]
fn an_invalid_github_setting_fails_instead_of_dropping_the_valid_ones() -> TestResult {
    let temp = module()?;
    write(
        temp.path(),
        "env.cue",
        &project(&ProjectFile {
            name: "app",
            runtime: "",
            ci: "ci: {\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tprovider: github: {runner: \"self-hosted\", timeoutMinutes: 4294967296}\n\tpipelines: default: {\n\t\ttasks: [_t.test]\n\t\twhen: branch: \"main\"\n\t}\n}",
            tasks: ECHO_TASKS,
        }),
    )?;
    let output = run(temp.path(), &["sync", "ci"])?;
    assert!(!output.status.success(), "{}", stdout(&output));
    let message = flattened(&stderr(&output));
    assert!(
        message.contains("ci.provider.github") && message.contains("timeoutMinutes"),
        "the error names the layer and the field: {message}"
    );
    assert_eq!(workflow_names(temp.path())?, Vec::<String>::new());
    let check = run(temp.path(), &["sync", "ci", "--check"])?;
    assert!(!check.status.success(), "check must fail too");
    Ok(())
}

/// Two projects, `alpha` with Hestia and `beta` without.
fn hestia_module() -> TestResult<tempfile::TempDir> {
    let temp = module()?;
    let ci = |contributors: &str, provider: &str| {
        format!(
            "ci: {{\n\tproviders: [\"github\"]\n\tcontributors: [{contributors}]\n\tpipelines: main: {{\n{provider}\t\ttasks: [_t.test]\n\t\twhen: branch: \"main\"\n\t}}\n}}"
        )
    };
    write(
        temp.path(),
        "alpha/env.cue",
        &project(&ProjectFile {
            name: "alpha",
            runtime: NIX_RUNTIME,
            ci: &ci(
                "c.#Nix, c.#Cuenv, c.#Hestia",
                "\t\tprovider: github: hestia: {}\n",
            ),
            tasks: ECHO_TASKS,
        }),
    )?;
    write(
        temp.path(),
        "beta/env.cue",
        &project(&ProjectFile {
            name: "beta",
            runtime: "",
            ci: &ci("c.#Cuenv", ""),
            tasks: ECHO_TASKS,
        }),
    )?;
    Ok(temp)
}

#[test]
fn syncing_a_project_without_hestia_keeps_the_gc_workflow_another_project_needs() -> TestResult {
    let temp = hestia_module()?;
    succeeded(&run(&temp.path().join("alpha"), &["sync", "ci"])?)?;
    assert!(workflow_names(temp.path())?.contains(&HESTIA_WORKFLOW.to_string()));

    succeeded(&run(&temp.path().join("beta"), &["sync", "ci"])?)?;
    assert_eq!(
        workflow_names(temp.path())?,
        vec![
            "alpha-main.yml".to_string(),
            "beta-main.yml".to_string(),
            HESTIA_WORKFLOW.to_string(),
        ]
    );
    // Neither project's check sees the other's sync as drift.
    succeeded(&run(&temp.path().join("beta"), &["sync", "ci", "--check"])?)?;
    succeeded(&run(
        &temp.path().join("alpha"),
        &["sync", "ci", "--check"],
    )?)?;
    Ok(())
}

#[test]
fn the_gc_workflow_goes_when_the_last_project_stops_using_hestia() -> TestResult {
    let temp = hestia_module()?;
    succeeded(&run(&temp.path().join("alpha"), &["sync", "ci"])?)?;
    let env = temp.path().join("alpha/env.cue");
    let without = fs::read_to_string(&env)?.replace("provider: github: hestia: {}", "");
    fs::write(&env, without)?;
    succeeded(&run(&temp.path().join("alpha"), &["sync", "ci"])?)?;
    assert_eq!(
        workflow_names(temp.path())?,
        vec!["alpha-main.yml".to_string()]
    );
    Ok(())
}

fn rules(owner: &str) -> String {
    format!(
        "package cuenv\n\nimport \"github.com/cuenv/cuenv/schema/rules\"\n\nrules.#DirectoryRules & {{\n\towners: rules: r: {{pattern: \"*.rs\", owners: [\"@{owner}\"]}}\n}}\n"
    )
}

#[test]
fn syncing_one_directory_keeps_the_codeowners_of_the_others() -> TestResult {
    let temp = module()?;
    for name in ["a", "b"] {
        write(
            temp.path(),
            &format!("{name}/.rules.cue"),
            &rules(&format!("team-{name}")),
        )?;
        write(
            temp.path(),
            &format!("{name}/env.cue"),
            &format!(
                "package cuenv\n\nimport \"github.com/cuenv/cuenv/schema\"\n\nschema.#Project\n\nname: \"{name}\"\n"
            ),
        )?;
    }
    succeeded(&run(temp.path(), &["sync", "rules", "-A"])?)?;
    let codeowners = temp.path().join(".github/CODEOWNERS");
    let full = fs::read_to_string(&codeowners)?;
    assert!(
        full.contains("/a/*.rs @team-a") && full.contains("/b/*.rs @team-b"),
        "{full}"
    );

    write(temp.path(), "a/.rules.cue", &rules("team-a2"))?;
    succeeded(&run(&temp.path().join("a"), &["sync", "rules"])?)?;
    let scoped = fs::read_to_string(&codeowners)?;
    assert!(
        scoped.contains("/a/*.rs @team-a2") && scoped.contains("/b/*.rs @team-b"),
        "a scoped sync rewrites its own entries and keeps the others:\n{scoped}"
    );
    succeeded(&run(&temp.path().join("b"), &["sync", "rules", "--check"])?)?;
    succeeded(&run(temp.path(), &["sync", "rules", "-A", "--check"])?)?;
    Ok(())
}

#[test]
fn a_broken_sibling_leaves_codeowners_alone_instead_of_dropping_its_entries() -> TestResult {
    let temp = module()?;
    for name in ["a", "b"] {
        write(
            temp.path(),
            &format!("{name}/.rules.cue"),
            &rules(&format!("team-{name}")),
        )?;
    }
    succeeded(&run(temp.path(), &["sync", "rules", "-A"])?)?;
    let codeowners = temp.path().join(".github/CODEOWNERS");
    let before = fs::read_to_string(&codeowners)?;

    write(
        temp.path(),
        "b/.rules.cue",
        "package cuenv\n\nthis is not cue\n",
    )?;
    write(temp.path(), "a/.rules.cue", &rules("team-a2"))?;
    let output = run(&temp.path().join("a"), &["sync", "rules"])?;
    assert!(!output.status.success(), "the failure is reported");
    assert_eq!(
        fs::read_to_string(&codeowners)?,
        before,
        "CODEOWNERS is not rebuilt from a partial set"
    );
    Ok(())
}

#[test]
fn an_export_scoped_to_a_project_runs_only_that_project() -> TestResult {
    let temp = module()?;
    let ci = "ci: {\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: main: {\n\t\ttasks: [_t.test]\n\t\twhen: branch: \"main\"\n\t}\n}";
    for name in ["alpha", "beta"] {
        write(
            temp.path(),
            &format!("{name}/env.cue"),
            &project(&ProjectFile {
                name,
                runtime: "",
                ci,
                tasks: ECHO_TASKS,
            }),
        )?;
    }
    for format in ["buildkite", "github-actions"] {
        let scoped = run(
            temp.path(),
            &[
                "ci",
                "--pipeline",
                "main",
                "--path",
                "alpha",
                "--export",
                format,
            ],
        )?;
        succeeded(&scoped)?;
        assert!(
            stdout(&scoped).contains("cuenv ci --pipeline main --path alpha"),
            "{format} export keeps the scope:\n{}",
            stdout(&scoped)
        );
        let whole = run(
            temp.path(),
            &["ci", "--pipeline", "main", "--export", format],
        )?;
        succeeded(&whole)?;
        assert!(
            !stdout(&whole).contains("--path"),
            "{format} export of the whole module has no scope:\n{}",
            stdout(&whole)
        );
    }
    Ok(())
}

#[test]
fn an_export_names_an_unsupported_format_even_when_there_is_nothing_to_export() -> TestResult {
    let temp = module()?;
    write(
        temp.path(),
        "env.cue",
        &project(&ProjectFile {
            name: "app",
            runtime: "",
            ci: "",
            tasks: ECHO_TASKS,
        }),
    )?;
    let output = run(
        temp.path(),
        &["ci", "--pipeline", "missing", "--export", "gitlab"],
    )?;
    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("not yet implemented"),
        "{}",
        stderr(&output)
    );
    Ok(())
}
