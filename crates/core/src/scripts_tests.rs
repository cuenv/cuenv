use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::{
    Detected, Drift, Location, Scan, ScriptDirectory, drift, into_tasks, package_of, render, scan,
};

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn directory(path: &str) -> ScriptDirectory {
    ScriptDirectory {
        path: path.to_string(),
        ..ScriptDirectory::default()
    }
}

#[test]
fn each_script_file_is_found_by_name() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    write(&root.join("scripts/release.sh"), "#!/usr/bin/env bash\n");
    write(&root.join("scripts/report.py"), "print('x')\n");
    write(&root.join("scripts/deploy.ts"), "#!/usr/bin/env bun\n");
    write(&root.join("scripts/README.md"), "# Scripts\n");
    write(&root.join("scripts/.hidden.sh"), "#!/bin/sh\n");
    write(&root.join("scripts/helpers.lib.sh"), "#!/bin/sh\n");
    write(&root.join("scripts/nested/inner.sh"), "#!/bin/sh\n");
    let found = scan(
        root,
        &[ScriptDirectory {
            prefix: "s-".to_string(),
            exclude: vec!["*.lib.sh".to_string()],
            ..directory("scripts")
        }],
    );
    assert!(found.clashes.is_empty(), "{:?}", found.clashes);
    let names: Vec<&str> = found.scripts.keys().map(String::as_str).collect();
    assert_eq!(names, ["s-deploy", "s-release", "s-report"]);
    assert_eq!(found.scripts["s-release"].file, "scripts/release.sh");
    assert_eq!(
        found.scripts["s-report"].detected,
        Detected::Program("python3".to_string())
    );
}

#[test]
fn files_that_would_share_a_name_are_no_scripts_until_renamed() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    write(&root.join("scripts/make.sh"), "#!/bin/sh\n");
    write(&root.join("scripts/make.ts"), "#!/usr/bin/env bun\n");
    let clashing = scan(root, &[directory("scripts")]);
    assert!(clashing.scripts.is_empty());
    assert!(clashing.clashes[0].contains("`scripts/make.sh` and `scripts/make.ts`"));

    let renamed = scan(
        root,
        &[ScriptDirectory {
            rename: BTreeMap::from([("make.ts".to_string(), "makeTs".to_string())]),
            ..directory("scripts")
        }],
    );
    assert_eq!(renamed.clashes, Vec::<String>::new());
    let names: Vec<&str> = renamed.scripts.keys().map(String::as_str).collect();
    assert_eq!(names, ["make", "makeTs"]);
}

#[cfg(unix)]
#[test]
fn links_and_directories_outside_the_project_are_never_scripts() {
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = project.path();
    write(&outside.path().join("evil.sh"), "#!/bin/sh\n");
    write(&root.join("scripts/ok.sh"), "#!/bin/sh\n");
    write(&root.join("shared/linked.sh"), "#!/bin/sh\n");
    std::os::unix::fs::symlink(outside.path().join("evil.sh"), root.join("scripts/evil.sh"))
        .unwrap();
    std::os::unix::fs::symlink(
        root.join("shared/linked.sh"),
        root.join("scripts/linked.sh"),
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("away")).unwrap();
    let found = scan(
        root,
        &[
            directory("scripts"),
            directory("away"),
            directory("missing"),
        ],
    );
    let names: Vec<&str> = found.scripts.keys().map(String::as_str).collect();
    assert_eq!(names, ["linked", "ok"]);
}

#[test]
fn the_generated_file_lists_each_script_and_drifts_when_one_changes() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    write(&root.join("scripts/build.sh"), "#!/usr/bin/env bash\n");
    write(&root.join("scripts/lint.sh"), "echo lint\n");
    write(&root.join("scripts/serve.js"), "#!/usr/bin/env node\n");
    write(&root.join("scripts/make-docs.py"), "\n");
    let directories = [directory("scripts")];

    let (state, found) = drift(root, Some(&directories));
    assert_eq!(state, Drift::Stale, "no file yet");
    let text = render("cuenv", &found);
    assert!(text.contains("\npackage cuenv\n"));
    // Values aligned as `cue fmt` aligns them.
    assert!(text.ends_with(
        "scripts: {\n\
         \tbuild:       {file: \"scripts/build.sh\"}\n\
         \tlint:        {file: \"scripts/lint.sh\"}\n\
         \t\"make-docs\": {file: \"scripts/make-docs.py\"}\n\
         \tserve:       {file: \"scripts/serve.js\"}\n\
         }\n"
    ));
    fs::write(root.join(super::GENERATED_FILE), &text).unwrap();
    assert_eq!(drift(root, Some(&directories)).0, Drift::None);

    // The package clause is the caller's, never drift.
    fs::write(root.join(super::GENERATED_FILE), render("examples", &found)).unwrap();
    assert_eq!(drift(root, Some(&directories)).0, Drift::None);

    write(&root.join("scripts/deploy.sh"), "#!/bin/sh\n");
    assert_eq!(drift(root, Some(&directories)).0, Drift::Stale);
    assert_eq!(drift(root, None).0, Drift::Orphaned);
}

fn converted(project: Value) -> (Value, BTreeMap<String, Vec<String>>) {
    let mut value = project;
    let mut problems = BTreeMap::new();
    let root = tempfile::tempdir().unwrap();
    let location = Location {
        root: root.path(),
        instance: "apps/web",
    };
    into_tasks(&mut value, location, &mut problems);
    (value, problems)
}

#[test]
fn each_script_runs_as_a_task_from_the_project() {
    let (value, problems) = converted(json!({
        "name": "web",
        "scriptDirs": {"scripts": {"hermetic": true, "inputs": ["schema/**"], "outputs": ["gen/**"]}},
        "scripts": {
            "release": {
                "file": "scripts/release.sh",
                "interpreter": "bash",
                "dependsOn": [{"cuenvRef": {"kind": "task", "project": "web", "name": "build"}}],
                "params": {"positional": [{"description": "version", "required": true}]},
            },
            "gen": {"file": "scripts/gen.py", "interpreter": "python3", "inputs": ["only/**"]},
        },
    }));
    assert!(problems.is_empty(), "{problems:?}");
    let release = &value["tasks"]["release"];
    assert_eq!(release["command"], "bash");
    assert_eq!(release["args"], json!(["scripts/release.sh"]));
    assert_eq!(
        release["inputs"],
        json!(["scripts/release.sh", "schema/**"])
    );
    assert_eq!(release["outputs"], json!(["gen/**"]));
    assert_eq!(release["hermetic"], true);
    assert_eq!(
        release["dir"],
        json!({"from": "module", "path": "apps/web"})
    );
    assert_eq!(release["_source"]["file"], "apps/web/scripts/release.sh");
    assert_eq!(release["description"], "Script scripts/release.sh (bash)");
    assert_eq!(release["dependsOn"][0]["cuenvRef"]["name"], "build");
    assert_eq!(release["params"]["positional"][0]["required"], true);
    // A script's own inputs replace its directory's; the script stays first.
    assert_eq!(
        value["tasks"]["gen"]["inputs"],
        json!(["scripts/gen.py", "only/**"])
    );
    // Loading names the dependency by its stamp; the rest reads as a task.
    let mut readable = release.clone();
    readable.as_object_mut().unwrap().remove("dependsOn");
    let task: crate::tasks::Task = serde_json::from_value(readable).unwrap();
    assert_eq!(task.script_file.unwrap().interpreter, "bash");
}

#[test]
fn a_script_keeps_a_scoped_value_and_a_secret_in_its_env() {
    let scoped = json!({"cuenvScopedVar": true, "default": "local", "production": "prod"});
    let secret = json!({"resolver": "exec", "command": "echo", "args": ["token"]});
    let (value, problems) = converted(json!({
        "name": "web",
        "scriptDirs": {"scripts": {"env": {"API_URL": scoped, "LEVEL": "info"}}},
        "scripts": {
            "release": {
                "file": "scripts/release.sh",
                "interpreter": "bash",
                "env": {"TOKEN": secret, "LEVEL": "debug"},
            },
        },
    }));
    assert!(problems.is_empty(), "{problems:?}");
    let env = &value["tasks"]["release"]["env"];
    assert_eq!(env["API_URL"], scoped);
    assert_eq!(env["TOKEN"], secret);
    // A script's own value replaces its directory's.
    assert_eq!(env["LEVEL"], "debug");
}

#[test]
fn a_script_a_pipeline_lists_is_named_like_a_task_reference() {
    let entry = json!({
        "file": "scripts/check.sh",
        "description": "Check things",
        "cuenvRef": {"kind": "task", "project": "web", "name": "check"},
    });
    let (value, problems) = converted(json!({
        "name": "web",
        "scripts": {"check": {"file": "scripts/check.sh", "interpreter": "bash"}},
        "ci": {"pipelines": {"main": {"tasks": [
            entry.clone(),
            {"task": entry, "matrix": {"arch": ["x64"]}},
            {"command": "make", "description": "inline"},
        ]}}},
    }));
    assert!(problems.is_empty(), "{problems:?}");
    let tasks = &value["ci"]["pipelines"]["main"]["tasks"];
    assert_eq!(tasks[0]["_name"], "check");
    assert_eq!(tasks[1]["task"]["_name"], "check");
    assert!(
        tasks[2].get("_name").is_none(),
        "an inline task is left as it is"
    );
}

#[test]
fn a_project_without_scripts_is_untouched() {
    let project = json!({"name": "web", "tasks": {"build": {"command": "make"}}});
    let (value, problems) = converted(project.clone());
    assert_eq!(value, project);
    assert!(problems.is_empty());
}

#[test]
fn scripts_that_cannot_run_or_clash_are_recorded_against_the_task() {
    let (value, problems) = converted(json!({
        "name": "app",
        "tasks": {"build": {"command": "make"}},
        "scripts": {
            "build": {"file": "scripts/build.sh", "interpreter": "sh"},
            "lint": {"file": "scripts/lint.sh"},
            "serve": {"file": "scripts/serve.js", "unsupported": "node"},
            "served": {"file": "scripts/served.js", "unsupported": "node", "interpreter": "bun"},
        },
    }));
    assert_eq!(value["tasks"]["build"]["command"], "make");
    assert!(problems["build"][0].contains("both a task and a script"));
    assert!(problems["lint"][0].contains("interpreter of `scripts/lint.sh` is ambiguous"));
    assert!(problems["serve"][0].contains("runs with `node`"));
    assert!(
        !problems.contains_key("served"),
        "an interpreter overrides the shebang"
    );
    assert_eq!(value["tasks"]["served"]["command"], "bun");
}

#[test]
fn a_rewrite_keeps_the_package_of_the_file() {
    let text = render("examples", &Scan::default());
    assert_eq!(package_of(&text), Some("examples"));
    assert_eq!(package_of("scripts: {}\n"), None);
}

#[test]
fn a_directory_outside_the_project_is_read_inside_the_module_only() {
    let module = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = module.path();
    write(
        &root.join("cue.mod/module.cue"),
        "module: \"example.com/m\"\n",
    );
    write(&root.join("ci/env.cue"), "package ci\n");
    write(&root.join("tools/ci/plan.sh"), "#!/bin/sh\n");
    write(&outside.path().join("evil.sh"), "#!/bin/sh\n");
    let mut tools = directory("tools/ci");
    tools.from = Some("module".to_string());
    let found = scan(
        &root.join("ci"),
        &[tools, directory(&outside.path().to_string_lossy())],
    );
    assert_eq!(found.scripts.len(), 1);
    assert_eq!(found.scripts["plan"].file, "../tools/ci/plan.sh");
}

#[test]
fn a_script_runs_where_it_says_with_its_env() {
    let (value, problems) = converted(json!({
        "name": "ci",
        "scriptDirs": {"tools/ci": {
            "from": "module",
            "dir": {"from": "module", "path": "."},
            "env": {"FORCE_COLOR": "0"},
        }},
        "scripts": {
            "plan": {"file": "../../tools/ci/plan.sh", "interpreter": "bash"},
            "deploy": {
                "file": "../../tools/ci/deploy.sh",
                "interpreter": "bash",
                "env": {"STAGE": "production"},
            },
        },
    }));
    assert!(problems.is_empty(), "{problems:?}");
    let plan = &value["tasks"]["plan"];
    assert_eq!(plan["dir"], json!({"from": "module", "path": "."}));
    assert_eq!(plan["command"], "bash");
    assert_eq!(plan["args"], json!(["tools/ci/plan.sh"]));
    assert_eq!(plan["env"], json!({"FORCE_COLOR": "0"}));
    assert_eq!(
        plan["inputs"][0],
        json!({"cuenvFiles": "module", "paths": ["tools/ci/plan.sh"]})
    );
    let deploy = &value["tasks"]["deploy"];
    assert_eq!(
        deploy["env"],
        json!({"FORCE_COLOR": "0", "STAGE": "production"})
    );
    assert_eq!(deploy["command"], "bash");
    assert_eq!(deploy["args"], json!(["tools/ci/deploy.sh"]));
}

#[test]
fn a_script_in_a_sequence_or_group_is_the_task_generated_for_it() {
    let script = json!({"file": "scripts/lint.sh", "cuenvRef": {"kind": "task", "project": "web", "name": "lint"}});
    let (value, problems) = converted(json!({
        "name": "web",
        "scriptDirs": {"scripts": {}},
        "scripts": {"lint": {"file": "scripts/lint.sh", "interpreter": "bash"}},
        "tasks": {
            "check": [{"command": "make"}, script.clone()],
            "all": {"type": "group", "a": [script.clone()], "dependsOn": [script]},
        },
    }));
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(value["tasks"]["check"][1]["command"], "bash");
    assert_eq!(
        value["tasks"]["check"][1]["args"],
        json!(["scripts/lint.sh"])
    );
    assert_eq!(value["tasks"]["all"]["a"][0]["command"], "bash");
    // A dependency stays a reference.
    assert_eq!(
        value["tasks"]["all"]["dependsOn"][0]["cuenvRef"]["name"],
        "lint"
    );
    assert!(
        value["tasks"]["all"]["dependsOn"][0]
            .get("command")
            .is_none()
    );
}

mod pipeline_properties {
    use super::{BTreeMap, converted};
    use proptest::prelude::*;
    use serde_json::{Value, json};

    fn script_entry(name: &str) -> Value {
        json!({
            "file": format!("scripts/{name}.sh"),
            "description": format!("About {name}"),
            "cuenvRef": {"kind": "task", "project": "web", "name": name},
        })
    }

    proptest! {
        /// Whichever scripts a project has and a pipeline lists, in any form,
        /// each listed script is named by its own task and nothing else is
        /// touched.
        #[test]
        fn every_script_a_pipeline_lists_is_named_by_its_task(
            names in proptest::collection::btree_set("[a-z][a-z0-9-]{0,8}", 1..5),
            matrix in proptest::collection::vec(any::<bool>(), 5),
        ) {
            let scripts: BTreeMap<String, Value> = names
                .iter()
                .map(|name| (name.clone(), json!({"file": format!("scripts/{name}.sh"), "interpreter": "bash"})))
                .collect();
            let entries: Vec<Value> = names
                .iter()
                .zip(matrix.iter().cycle())
                .map(|(name, as_matrix)| {
                    if *as_matrix {
                        json!({"task": script_entry(name), "matrix": {"arch": ["x64"]}})
                    } else {
                        script_entry(name)
                    }
                })
                .collect();
            let inline = json!({"command": "make", "description": "inline"});
            let mut listed = entries.clone();
            listed.push(inline.clone());
            let (value, problems) = converted(json!({
                "name": "web",
                "scripts": scripts,
                "ci": {"pipelines": {"main": {"tasks": listed}}},
            }));
            prop_assert!(problems.is_empty(), "{:?}", problems);
            let tasks = value["ci"]["pipelines"]["main"]["tasks"].as_array().expect("tasks");
            for (name, entry) in names.iter().zip(tasks) {
                let reference = if entry.get("matrix").is_some() { &entry["task"] } else { entry };
                prop_assert_eq!(reference["_name"].as_str(), Some(name.as_str()));
            }
            prop_assert_eq!(tasks.last(), Some(&inline));
        }
    }
}

#[test]
fn a_script_outside_the_project_is_written_without_its_interpreter_and_read_on_load() {
    let module = tempfile::tempdir().unwrap();
    let root = module.path();
    write(&root.join("cue.mod/module.cue"), "module: \"x.dev/m\"\n");
    write(&root.join("tools/ci/plan.sh"), "#!/usr/bin/env bash\n");
    write(&root.join("tools/ci/serve.js"), "#!/usr/bin/env node\n");
    write(&root.join("tools/ci/loose.sh"), "echo loose\n");
    let project = root.join("ci");
    fs::create_dir_all(&project).unwrap();
    let directories = [ScriptDirectory {
        from: Some("module".to_string()),
        prefix: "ci-".to_string(),
        ..directory("tools/ci")
    }];
    let found = scan(&project, &directories);
    let text = render("ci", &found);
    assert!(text.ends_with(
        "scripts: {\n\
         \t\"ci-loose\": {file: \"../tools/ci/loose.sh\"}\n\
         \t\"ci-plan\":  {file: \"../tools/ci/plan.sh\"}\n\
         \t\"ci-serve\": {file: \"../tools/ci/serve.js\"}\n\
         }\n"
    ));

    // Loaded, the file is read for what runs it, and named from the project.
    let mut value = json!({
        "name": "ci",
        "scriptDirs": {"tools/ci": {"from": "module", "prefix": "ci-"}},
        "scripts": {
            "ci-plan": {"file": "../tools/ci/plan.sh"},
            "ci-serve": {"file": "../tools/ci/serve.js"},
            "ci-loose": {"file": "../tools/ci/loose.sh"},
        },
    });
    let mut problems = BTreeMap::new();
    let location = Location {
        root,
        instance: "ci",
    };
    into_tasks(&mut value, location, &mut problems);
    let plan = &value["tasks"]["ci-plan"];
    assert_eq!(plan["command"], "bash");
    assert_eq!(plan["_cuenvScript"]["path"], "../tools/ci/plan.sh");
    assert!(problems["ci-serve"][0].contains("node"), "{problems:?}");
    assert!(
        problems["ci-loose"][0].contains("ambiguous"),
        "{problems:?}"
    );
}

#[test]
fn the_list_form_of_script_dirs_names_its_rewrite() {
    let error = ScriptDirectory::declared(&json!([{"path": "tools"}])).unwrap_err();
    assert!(error.contains("map keyed by directory"), "{error}");

    let declared = ScriptDirectory::declared(&json!({
        "tools/ci": {"from": "module", "prefix": "ci-"},
        "scripts": {},
    }))
    .unwrap();
    let paths: Vec<_> = declared
        .iter()
        .map(|directory| directory.path.as_str())
        .collect();
    assert_eq!(paths, ["scripts", "tools/ci"]);
    assert_eq!(declared[1].from.as_deref(), Some("module"));
}
