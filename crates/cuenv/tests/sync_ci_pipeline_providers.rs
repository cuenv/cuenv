//! `cuenv sync ci` honours per-pipeline `providers`.
//!
//! A pipeline whose `providers` list leaves out `github` gets no GitHub
//! workflow, and `tartan` pipelines generate nothing because the forge runs
//! them itself with `cuenv ci --context-file`.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const CUENV_BIN: &str = env!("CARGO_BIN_EXE_cuenv");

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

/// Run `cuenv sync ci` in a scratch repository whose `env.cue` holds `ci`.
fn sync(ci: &str) -> TestResult<(Output, tempfile::TempDir)> {
    let repo = repo_root()?;
    let temp = tempfile::Builder::new()
        .prefix("cuenv_pipeline_providers_")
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
    fs::write(
        root.join("env.cue"),
        format!(
            "package cuenv\n\nimport (\n\t\"github.com/cuenv/cuenv/schema\"\n\tc \"github.com/cuenv/cuenv/contrib/contributors\"\n)\n\nschema.#Project\n\nlet _t = tasks\n\nname: \"app\"\n\n{ci}\n\ntasks: {{\n\ttest: schema.#Task & {{command: \"echo\", args: [\"test\"], inputs: [\"env.cue\"]}}\n\timage: schema.#Task & {{command: \"echo\", args: [\"image\"], inputs: [\"env.cue\"]}}\n}}\n"
        ),
    )?;
    gix::init(root)?;

    let output = std::process::Command::new(CUENV_BIN)
        .args(["sync", "ci"])
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::var("HOME").unwrap_or_default())
        .output()?;
    Ok((output, temp))
}

fn workflows(root: &Path) -> TestResult<Vec<String>> {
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

#[test]
fn a_tartan_pipeline_gets_no_github_workflow() -> TestResult {
    let (output, temp) = sync(
        "ci: {\n\tproviders: [\"github\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: {\n\t\tdefault: tasks: [_t.test]\n\t\timage: {\n\t\t\tproviders: [\"tartan\"]\n\t\t\ttasks: [_t.image]\n\t\t}\n\t}\n}",
    )?;
    assert!(
        output.status.success(),
        "sync ci failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(workflows(temp.path())?, vec!["app-default.yml".to_string()]);
    Ok(())
}

#[test]
fn a_project_with_only_tartan_pipelines_syncs_nothing() -> TestResult {
    let (output, temp) = sync(
        "ci: {\n\tproviders: [\"tartan\"]\n\tcontributors: [c.#Cuenv]\n\tpipelines: default: tasks: [_t.test]\n}",
    )?;
    assert!(
        output.status.success(),
        "sync ci failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(workflows(temp.path())?, Vec::<String>::new());
    Ok(())
}
