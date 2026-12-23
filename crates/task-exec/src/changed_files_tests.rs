use super::{ChangeScope, ExpandRequest, Expansion, expand, relative_path};
use crate::cache::HasherRoot;
use cuenv_manifest::tasks::{ChangedFilesArg, Input, Task};
use cuenv_vcs::WalkHasher;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn workspace() -> TempDir {
    let dir = TempDir::new().unwrap();
    for file in [
        "src/a.ts",
        "src/b.ts",
        "src/deep/c.ts",
        "src/notes.md",
        "docs/x.md",
    ] {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file).unwrap();
    }
    dir
}

fn lint_task(filter: &[&str]) -> Task {
    let placeholder = ChangedFilesArg {
        filter: filter.iter().map(|pattern| (*pattern).to_owned()).collect(),
    }
    .to_placeholder();
    Task {
        command: "eslint".to_owned(),
        args: vec!["--max-warnings=0".to_owned(), placeholder],
        inputs: vec![Input::Path("src/**/*.ts".to_owned())],
        ..Task::default()
    }
}

/// Where a task runs: the project and the directory below it.
struct Place<'path> {
    root: &'path Path,
    workdir: &'path Path,
}

impl<'path> Place<'path> {
    /// A task that runs in the project's own directory.
    const fn at(root: &'path Path) -> Self {
        Self {
            root,
            workdir: root,
        }
    }
}

async fn expanded(scope: &ChangeScope, place: Place<'_>, task: &Task) -> Result<Expansion, String> {
    let Place { root, workdir } = place;
    let hasher = WalkHasher::new(root);
    expand(
        scope,
        ExpandRequest {
            task_name: "lint",
            task,
            project_root: root,
            workdir,
            hasher: HasherRoot {
                hasher: &hasher,
                root,
            },
        },
    )
    .await
    .map_err(|error| error.to_string())
}

fn args_of(expansion: Expansion) -> Vec<String> {
    match expansion {
        Expansion::Task(task) => task.args,
        Expansion::NothingChanged => panic!("expected the task to keep running"),
    }
}

fn compared(root: &Path, files: &[&str]) -> ChangeScope {
    ChangeScope::compared(root, files.iter().map(PathBuf::from))
}

#[tokio::test]
async fn without_a_comparison_every_input_the_filter_matches_is_listed() {
    let dir = workspace();
    let task = lint_task(&["src/**/*.ts"]);

    let args = args_of(
        expanded(&ChangeScope::Unknown, Place::at(dir.path()), &task)
            .await
            .unwrap(),
    );

    assert_eq!(
        args,
        ["--max-warnings=0", "src/a.ts", "src/b.ts", "src/deep/c.ts"]
    );
}

#[tokio::test]
async fn a_comparison_lists_only_the_inputs_that_changed() {
    let dir = workspace();
    let task = lint_task(&["src/**/*.ts"]);
    // `docs/x.md` is no input of the task, and `src/notes.md` fails its
    // filter: neither is listed although both changed.
    let scope = compared(
        dir.path(),
        &["src/b.ts", "src/deep/c.ts", "src/notes.md", "docs/x.md"],
    );

    let args = args_of(
        expanded(&scope, Place::at(dir.path()), &task)
            .await
            .unwrap(),
    );

    assert_eq!(args, ["--max-warnings=0", "src/b.ts", "src/deep/c.ts"]);
}

#[tokio::test]
async fn the_filter_narrows_the_list() {
    let dir = workspace();
    let task = lint_task(&["src/deep"]);

    let args = args_of(
        expanded(&ChangeScope::Unknown, Place::at(dir.path()), &task)
            .await
            .unwrap(),
    );

    assert_eq!(args, ["--max-warnings=0", "src/deep/c.ts"]);
}

#[tokio::test]
async fn an_empty_filter_means_every_input() {
    let dir = workspace();
    let task = lint_task(&[]);
    let scope = compared(dir.path(), &["src/a.ts"]);

    let args = args_of(
        expanded(&scope, Place::at(dir.path()), &task)
            .await
            .unwrap(),
    );

    assert_eq!(args, ["--max-warnings=0", "src/a.ts"]);
}

#[tokio::test]
async fn nothing_changed_means_the_task_does_not_run() {
    let dir = workspace();
    let task = lint_task(&["src/**/*.ts"]);
    let scope = compared(dir.path(), &["docs/x.md"]);

    let outcome = expanded(&scope, Place::at(dir.path()), &task)
        .await
        .unwrap();

    assert!(matches!(outcome, Expansion::NothingChanged), "{outcome:?}");
}

#[tokio::test]
async fn paths_are_relative_to_the_working_directory() {
    let dir = workspace();
    let task = lint_task(&["src/deep"]);
    let workdir = dir.path().join("src");

    let args = args_of(
        expanded(
            &ChangeScope::Unknown,
            Place {
                root: dir.path(),
                workdir: &workdir,
            },
            &task,
        )
        .await
        .unwrap(),
    );
    assert_eq!(args, ["--max-warnings=0", "deep/c.ts"]);

    let sibling = dir.path().join("docs");
    let args = args_of(
        expanded(
            &ChangeScope::Unknown,
            Place {
                root: dir.path(),
                workdir: &sibling,
            },
            &task,
        )
        .await
        .unwrap(),
    );
    assert_eq!(args, ["--max-warnings=0", "../src/deep/c.ts"]);
}

#[tokio::test]
async fn a_file_outside_the_compared_checkout_counts_as_changed() {
    let dir = workspace();
    let elsewhere = TempDir::new().unwrap();
    let task = lint_task(&["src/**/*.ts"]);
    // The comparison covered another checkout, so it says nothing of these
    // files: leaving them out would hide them.
    let scope = compared(elsewhere.path(), &["unrelated.ts"]);

    let args = args_of(
        expanded(&scope, Place::at(dir.path()), &task)
            .await
            .unwrap(),
    );

    assert_eq!(args.len(), 4, "{args:?}");
}

#[tokio::test]
async fn a_task_without_path_inputs_is_refused() {
    let dir = workspace();
    let mut task = lint_task(&[]);
    task.inputs.clear();

    let error = expanded(&ChangeScope::Unknown, Place::at(dir.path()), &task)
        .await
        .unwrap_err();

    assert!(error.contains("declares no path inputs"), "{error}");
}

#[tokio::test]
async fn a_filter_that_is_not_a_pattern_is_refused() {
    let dir = workspace();
    let task = lint_task(&["src/[unclosed"]);

    let error = expanded(&ChangeScope::Unknown, Place::at(dir.path()), &task)
        .await
        .unwrap_err();

    assert!(error.contains("invalid pattern"), "{error}");
}

#[tokio::test]
async fn a_list_too_long_for_a_command_is_refused() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    // 1,200 paths of about 250 bytes each exceed the limit.
    for index in 0..1200 {
        let name = format!("{index:04}{}.ts", "x".repeat(240));
        std::fs::write(dir.path().join("src").join(name), "").unwrap();
    }
    let task = lint_task(&[]);

    let error = expanded(&ChangeScope::Unknown, Place::at(dir.path()), &task)
        .await
        .unwrap_err();

    assert!(error.contains("do not fit in one command"), "{error}");
}

#[test]
fn a_path_is_found_from_another_directory() {
    assert_eq!(
        relative_path(Path::new("/p/src"), Path::new("/p/src/a.ts")),
        PathBuf::from("a.ts")
    );
    assert_eq!(
        relative_path(Path::new("/p/docs"), Path::new("/p/src/a.ts")),
        PathBuf::from("../src/a.ts")
    );
    assert_eq!(
        relative_path(Path::new("/p/a/b"), Path::new("/p/x.ts")),
        PathBuf::from("../../x.ts")
    );
}

#[test]
fn the_placeholder_round_trips_and_other_strings_are_left_alone() {
    let arg = ChangedFilesArg {
        filter: vec!["src/**/*.ts".to_owned()],
    };
    assert_eq!(ChangedFilesArg::parse(&arg.to_placeholder()), Some(arg));
    assert_eq!(ChangedFilesArg::parse("--max-warnings=0"), None);
    assert!(cuenv_manifest::tasks::has_changed_files(&[
        "x".to_owned(),
        ChangedFilesArg::default().to_placeholder()
    ]));
    assert!(!cuenv_manifest::tasks::has_changed_files(&["x".to_owned()]));
}

#[test]
fn the_cue_value_is_read_into_the_argument() {
    let value = serde_json::json!({"cuenvChangedFiles": true, "filter": ["a/**"]});
    assert_eq!(
        ChangedFilesArg::from_json(&value),
        Some(ChangedFilesArg {
            filter: vec!["a/**".to_owned()]
        })
    );
    let bare = serde_json::json!({"cuenvChangedFiles": true});
    assert_eq!(
        ChangedFilesArg::from_json(&bare),
        Some(ChangedFilesArg::default())
    );
    assert_eq!(ChangedFilesArg::from_json(&serde_json::json!("src")), None);
    assert_eq!(
        ChangedFilesArg::from_json(&serde_json::json!({"cuenvOutputRef": true})),
        None
    );
}

mod runs {
    use super::{ChangeScope, ChangedFilesArg, Input, Path, PathBuf, Task, compared, workspace};
    use crate::test_utils::cached_executor;
    use cuenv_manifest::tasks::{TaskCacheMode, TaskCachePolicy};
    use tempfile::TempDir;

    /// Appends `ran` to `counter`, then every file it was handed that exists
    /// where it runs to `seen`.
    fn recording_task(outside: &Path) -> Task {
        let script = format!(
            "echo ran >> '{counter}'; for f in \"$@\"; do test -f \"$f\" && echo \"$f\" >> '{seen}'; done; cat src/a.ts > out.txt",
            counter = outside.join("counter").display(),
            seen = outside.join("seen").display(),
        );
        Task {
            command: "sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                script,
                "sh".to_owned(),
                ChangedFilesArg::default().to_placeholder(),
            ],
            inputs: vec![Input::Path("src/**/*.ts".to_owned())],
            outputs: vec!["out.txt".to_owned()],
            ..Task::default()
        }
    }

    /// The task, with its result cached.
    fn cached(task: Task) -> Task {
        Task {
            cache: Some(TaskCachePolicy {
                mode: TaskCacheMode::ReadWrite,
                max_age: None,
            }),
            ..task
        }
    }

    fn lines(path: PathBuf) -> Vec<String> {
        std::fs::read_to_string(path)
            .map_or_default(|text| text.lines().map(str::to_owned).collect())
    }

    #[tokio::test]
    async fn the_process_gets_the_listed_files_and_finds_each_where_it_runs() {
        let workspace = workspace();
        let cache_root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let scope = compared(
            workspace.path(),
            &["src/b.ts", "src/deep/c.ts", "docs/x.md"],
        );
        let executor = cached_executor(workspace.path(), cache_root.path(), scope);

        let result = executor
            .execute_task("lint", &recording_task(outside.path()))
            .await
            .unwrap();

        assert!(result.success, "{result:?}");
        assert_eq!(
            lines(outside.path().join("seen")),
            ["src/b.ts", "src/deep/c.ts"]
        );
    }

    #[tokio::test]
    async fn another_list_is_another_cache_entry_and_the_same_list_is_a_hit() {
        let workspace = workspace();
        let cache_root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let task = cached(recording_task(outside.path()));
        let run = |files: &'static [&'static str]| {
            let executor = cached_executor(
                workspace.path(),
                cache_root.path(),
                compared(workspace.path(), files),
            );
            let task = task.clone();
            async move { executor.execute_task("lint", &task).await.unwrap() }
        };

        let first = run(&["src/a.ts"]).await;
        assert!(first.success && !first.from_cache, "{first:?}");

        let same = run(&["src/a.ts"]).await;
        assert!(same.from_cache, "the same list should be a hit: {same:?}");

        let other = run(&["src/b.ts"]).await;
        assert!(
            other.success && !other.from_cache,
            "a list that differs must not hit the entry of another: {other:?}"
        );

        let again = run(&["src/b.ts"]).await;
        assert!(again.from_cache, "{again:?}");
        assert_eq!(lines(outside.path().join("counter")), ["ran", "ran"]);
    }

    #[tokio::test]
    async fn a_task_with_nothing_changed_is_skipped_and_counts_as_done() {
        let workspace = workspace();
        let cache_root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let scope = compared(workspace.path(), &["docs/x.md"]);
        let executor = cached_executor(workspace.path(), cache_root.path(), scope);

        let result = executor
            .execute_task("lint", &recording_task(outside.path()))
            .await
            .unwrap();

        assert!(result.success && !result.from_cache, "{result:?}");
        assert!(
            lines(outside.path().join("counter")).is_empty(),
            "the tool must not run without files"
        );
    }

    #[tokio::test]
    async fn a_run_that_compared_nothing_lists_every_input() {
        let workspace = workspace();
        let cache_root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let executor = cached_executor(workspace.path(), cache_root.path(), ChangeScope::Unknown);

        executor
            .execute_task("lint", &recording_task(outside.path()))
            .await
            .unwrap();

        assert_eq!(
            lines(outside.path().join("seen")),
            ["src/a.ts", "src/b.ts", "src/deep/c.ts"]
        );
    }
}
