//! Checking the rewrite before it is written.
//!
//! The rewritten files go into a copy of the module, the copy is evaluated,
//! and every consumer of every project is compared with what it received
//! before: the same variables with the same values, with no environment
//! selected and under each environment the project names.

use super::legacy::{
    ACTIONS, Consumer, ConsumerKind, LegacyEnv, Scope, Selection, inline_pipeline_tasks,
    leaf_tasks, parse_contexts,
};
use super::{Instance, load_instances, module};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// What checking found.
#[derive(Debug, Default)]
pub(super) struct Verification {
    /// Files the rewrite must not touch, with why.
    pub(super) failures: Vec<(String, String)>,
    /// A line for the report about what was checked.
    pub(super) checked: String,
}

/// How many differences are reported for one project.
const REPORTED_PER_PROJECT: usize = 5;

/// What to check.
pub(super) struct Check<'run> {
    pub(super) module_root: &'run Path,
    pub(super) package: &'run str,
    pub(super) instances: &'run [Instance],
    pub(super) new_texts: &'run BTreeMap<String, String>,
    /// A cuenv checkout whose schema replaces the module's.
    pub(super) schema: Option<&'run Path>,
}

/// Check the rewritten files.
pub(super) fn check(request: &Check<'_>) -> Verification {
    let Check {
        module_root,
        package,
        instances,
        new_texts,
        schema,
    } = *request;
    if schema.is_none() && !schema_has_vars(module_root) {
        return Verification {
            failures: Vec::new(),
            checked: "not verified: the module's cuenv schema predates `vars`. Pass --schema DIR with a cuenv checkout, or update the schema dependency and check each project with `cuenv env print --task NAME`.".to_string(),
        };
    }
    let scratch = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => {
            return Verification {
                failures: Vec::new(),
                checked: format!("not verified: cannot make a scratch copy: {error}"),
            };
        }
    };
    let overrides = Overrides {
        texts: new_texts,
        schema,
    };
    if let Err(error) = copy_module(module_root, scratch.path(), &overrides) {
        return Verification {
            failures: Vec::new(),
            checked: format!("not verified: cannot copy the module: {error}"),
        };
    }
    let rewritten = match load_instances(scratch.path(), package) {
        Ok(instances) => instances,
        Err(error) => {
            let file = new_texts.keys().next().cloned().unwrap_or_default();
            return Verification {
                failures: vec![(
                    file,
                    format!("the rewritten module does not evaluate: {error}"),
                )],
                checked: String::new(),
            };
        }
    };
    compare(instances, &rewritten, new_texts)
}

fn compare(
    before: &[Instance],
    after: &[Instance],
    new_texts: &BTreeMap<String, String>,
) -> Verification {
    let after_by_dir: BTreeMap<&str, &Instance> =
        after.iter().map(|i| (i.dir.as_str(), i)).collect();
    let mut verification = Verification::default();
    let mut consumers = 0usize;
    let mut projects = 0usize;
    for old in before {
        if !old.is_project() || old.json.get("env").is_none() {
            continue;
        }
        let Some(new) = after_by_dir.get(old.dir.as_str()) else {
            verification.failures.push((
                blame(old, new_texts),
                format!("the project in `{}` no longer evaluates", old.dir),
            ));
            continue;
        };
        projects += 1;
        let differences = differences(old, new);
        consumers += differences.checked;
        for message in differences.found.into_iter().take(REPORTED_PER_PROJECT) {
            verification.failures.push((
                blame(old, new_texts),
                format!("in `{}`: {message}", old.dir),
            ));
        }
    }
    if verification.failures.is_empty() {
        verification.checked = format!(
            "verified: {consumers} consumers of {projects} projects receive the same variables with the same values as before"
        );
    }
    verification
}

/// The file to name for a difference: the one of the project's own directory
/// that was rewritten, else any that was.
fn blame(instance: &Instance, new_texts: &BTreeMap<String, String>) -> String {
    instance
        .files
        .iter()
        .find(|file| new_texts.contains_key(*file) && super::dir_of(file) == instance.dir)
        .or_else(|| {
            instance
                .files
                .iter()
                .find(|file| new_texts.contains_key(*file))
        })
        .or_else(|| new_texts.keys().next())
        .cloned()
        .unwrap_or_default()
}

struct Differences {
    checked: usize,
    found: Vec<String>,
}

/// A consumer, its own `env` in the old project and its `env` in the rewritten one.
type ConsumerRow = (Consumer, Map<String, Value>, Map<String, Value>);

fn differences(old: &Instance, new: &Instance) -> Differences {
    let mut found = Vec::new();
    let mut checked = 0;
    let Some(env) = old.json.get("env") else {
        return Differences { checked, found };
    };
    let Ok(legacy) = LegacyEnv::parse(env) else {
        return Differences { checked, found };
    };
    let contexts = parse_contexts(old.json.get("contexts"));
    let inline = inline_pipeline_tasks(&old.json);
    let mut tasks = leaf_tasks(old.json.get("tasks"));
    tasks.extend(inline.iter().map(|task| task.info.clone()));
    let new_tasks = leaf_tasks(new.json.get("tasks"));
    let scope = Scope {
        env: &legacy,
        contexts: &contexts,
        tasks: &tasks,
    };
    let mut named: BTreeSet<String> = legacy.environments().into_iter().collect();
    named.extend(pipeline_environments(&old.json));
    let mut selections: Vec<Option<String>> = vec![None];
    selections.extend(named.into_iter().map(Some));

    let mut consumers: Vec<ConsumerRow> = Vec::new();
    for task in &tasks {
        // An inline pipeline task is a copy of its own, found where it was.
        let inline_at = inline.iter().find(|inline| inline.info.name == task.name);
        let new_env = match inline_at {
            Some(inline_task) => object(new.json.pointer(&format!("{}/env", inline_task.pointer))),
            None => new_tasks
                .iter()
                .find(|candidate| candidate.name == task.name)
                .map_or_default(|candidate| candidate.env.clone()),
        };
        consumers.push((
            Consumer {
                kind: ConsumerKind::Task,
                name: task.name.clone(),
            },
            task.env.clone(),
            new_env,
        ));
    }
    if let Some(services) = old.json.get("services").and_then(Value::as_object) {
        for (name, service) in services {
            consumers.push((
                Consumer {
                    kind: ConsumerKind::Service,
                    name: name.clone(),
                },
                object(service.get("env")),
                object(new.json.pointer(&format!("/services/{name}/env"))),
            ));
        }
    }
    consumers.push((
        Consumer {
            kind: ConsumerKind::Shell,
            name: String::new(),
        },
        Map::new(),
        object(new.json.pointer("/shell/env")),
    ));
    if old.json.get("infrastructure").is_some() {
        consumers.push((
            Consumer {
                kind: ConsumerKind::Infrastructure,
                name: String::new(),
            },
            Map::new(),
            object(new.json.pointer("/infrastructure/env")),
        ));
    }
    for command in legacy.exec_commands() {
        consumers.push((
            Consumer {
                kind: ConsumerKind::Exec,
                name: command.clone(),
            },
            Map::new(),
            object(new.json.pointer(&format!("/exec/{command}/env"))),
        ));
    }

    let new_contexts = new.json.get("contexts").and_then(Value::as_object);
    for (consumer, own, after) in &consumers {
        checked += 1;
        // The infrastructure engine is checked once per action, since a
        // policy could limit a variable to some actions.
        let actions: Vec<Option<&str>> = if consumer.kind == ConsumerKind::Infrastructure {
            ACTIONS.iter().map(|action| Some(*action)).collect()
        } else {
            vec![None]
        };
        // A `#When` context that sets a variable is taken as active on its
        // own, with each environment, so that a variable set only while a
        // context and an environment both hold is compared too.
        let always = scope.always_active(consumer.kind);
        let mut active: Vec<Option<String>> = vec![None];
        active.extend(scope.when_contexts(consumer.kind).into_iter().map(Some));
        'consumer: for selection in &selections {
            for context in &active {
                for action in &actions {
                    let chosen = Selection {
                        environment: selection.as_deref(),
                        action: *action,
                        context: context.as_deref(),
                        always: &always,
                    };
                    let expected = {
                        let mut expected = scope.resolve(consumer, &chosen);
                        for (name, value) in own {
                            expected.insert(name.clone(), value.clone());
                        }
                        expected
                    };
                    let actual = selected(after, &chosen, new_contexts);
                    // A variable an inline pipeline task lacks is reported as
                    // INCOMPLETE when the files are planned; a wrong value is
                    // a failure.
                    let lacks_only = consumer.name.starts_with("ci.pipelines.")
                        && actual
                            .iter()
                            .all(|(name, value)| expected.get(name) == Some(value));
                    if expected != actual && !lacks_only {
                        let mut text = describe(
                            consumer,
                            selection.as_deref(),
                            &Comparison {
                                expected: &expected,
                                actual: &actual,
                            },
                        );
                        if let Some(context) = context {
                            let _ = write!(text, " while context `{context}` is active");
                        }
                        if let Some(action) = action {
                            let _ = write!(text, " for `{action}`");
                        }
                        found.push(text);
                        break 'consumer;
                    }
                }
            }
        }
    }
    Differences { checked, found }
}

fn object(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn pipeline_environments(project: &Value) -> BTreeSet<String> {
    project
        .pointer("/ci/pipelines")
        .and_then(Value::as_object)
        .map_or_default(|pipelines| {
            pipelines
                .values()
                .filter_map(|p| {
                    p.get("environment")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
}

/// What a consumer should receive and what it does.
struct Comparison<'a> {
    expected: &'a BTreeMap<String, Value>,
    actual: &'a BTreeMap<String, Value>,
}

/// A consumer's `env` with its scoped values chosen for the selection.
fn selected(
    env: &Map<String, Value>,
    selection: &Selection,
    contexts: Option<&Map<String, Value>>,
) -> BTreeMap<String, Value> {
    let Selection {
        environment,
        action,
        context: active,
        always,
    } = *selection;
    let mut chosen = BTreeMap::new();
    for (name, value) in env {
        let is_scoped = value
            .as_object()
            .is_some_and(|fields| fields.get("cuenvScopedVar") == Some(&Value::Bool(true)));
        if !is_scoped {
            chosen.insert(name.clone(), value.clone());
            continue;
        }
        let fields = value.as_object();
        let by_context = fields.and_then(|fields| {
            for key in active.into_iter().chain(always.iter().map(String::as_str)) {
                if let Some(value) = fields.get(key) {
                    return Some(value);
                }
            }
            let action = action?;
            fields.iter().find_map(|(key, value)| {
                let body = contexts?.get(key)?.as_object()?;
                if !body
                    .keys()
                    .all(|fact| fact == "infrastructure" || fact == "consumer")
                {
                    return None;
                }
                let pattern = body.get("infrastructure")?.as_str()?;
                Regex::new(&format!("^(?:{pattern})$"))
                    .is_ok_and(|regex| regex.is_match(action))
                    .then_some(value)
            })
        });
        let pick = by_context
            .or_else(|| environment.and_then(|e| fields.and_then(|f| f.get(e))))
            .or_else(|| fields.and_then(|f| f.get("default")));
        if let Some(pick) = pick {
            chosen.insert(name.clone(), pick.clone());
        }
    }
    chosen
}

fn describe(consumer: &Consumer, environment: Option<&str>, comparison: &Comparison) -> String {
    let Comparison { expected, actual } = *comparison;
    let who = match consumer.kind {
        ConsumerKind::Task => format!("task `{}`", consumer.name),
        ConsumerKind::Service => format!("service `{}`", consumer.name),
        ConsumerKind::Exec => format!("exec `{}`", consumer.name),
        ConsumerKind::Shell => "the shell".to_string(),
        ConsumerKind::Infrastructure => "infrastructure".to_string(),
    };
    let under = environment.map_or_else(String::new, |e| format!(" under -e {e}"));
    let missing: Vec<&String> = expected
        .keys()
        .filter(|k| !actual.contains_key(*k))
        .collect();
    let extra: Vec<&String> = actual
        .keys()
        .filter(|k| !expected.contains_key(*k))
        .collect();
    let changed: Vec<&String> = expected
        .iter()
        .filter(|(k, v)| actual.get(*k).is_some_and(|a| a != *v))
        .map(|(k, _)| k)
        .collect();
    let mut parts = Vec::new();
    if !missing.is_empty() {
        parts.push(format!("no longer receives {}", join(&missing)));
    }
    if !extra.is_empty() {
        parts.push(format!("now also receives {}", join(&extra)));
    }
    if !changed.is_empty() {
        let first = changed[0];
        parts.push(format!(
            "receives a different value for {} (`{first}` was {}, is {})",
            join(&changed),
            short(expected.get(first)),
            short(actual.get(first))
        ));
    }
    format!("{who}{under} {}", parts.join(" and "))
}

fn short(value: Option<&Value>) -> String {
    let text = value.map_or_else(|| "nothing".to_string(), Value::to_string);
    if text.chars().count() > 100 {
        format!("{}...", text.chars().take(100).collect::<String>())
    } else {
        text
    }
}

fn join(names: &[&String]) -> String {
    names
        .iter()
        .map(|n| n.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

// =============================================================================
// The scratch copy
// =============================================================================

/// Whether the module's cuenv schema has `vars`: the cuenv repository itself,
/// a vendored copy that has it, or a dependency at 1.0 or later.
fn schema_has_vars(module_root: &Path) -> bool {
    let vendored = module_root.join("cue.mod/pkg/github.com/cuenv/cuenv/schema/scoped.cue");
    if vendored.exists() || module_root.join("schema/scoped.cue").exists() {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(module_root.join("cue.mod/module.cue")) else {
        return false;
    };
    // A module that lists both majors is left with the `@v1` one.
    let text = module::repaired(&text);
    text.lines()
        .skip_while(|line| !line.contains("github.com/cuenv/cuenv@"))
        .find_map(|line| line.trim().strip_prefix("v:"))
        .map(|version| version.trim().trim_matches('"').trim_start_matches('v'))
        .and_then(|version| {
            version
                .split('.')
                .next()
                .and_then(|major| major.parse::<u64>().ok())
        })
        .is_some_and(|major| major >= 1)
}

/// What a scratch copy of the module changes: files with new text, and a
/// cuenv checkout to vendor in place of the module's cuenv dependency.
pub(super) struct Overrides<'a> {
    pub(super) texts: &'a BTreeMap<String, String>,
    pub(super) schema: Option<&'a Path>,
}

/// Directories a scratch copy leaves out.
const SKIPPED: [&str; 5] = [".git", "node_modules", "target", ".direnv", "result"];

pub(super) fn copy_module(from: &Path, to: &Path, overrides: &Overrides) -> std::io::Result<()> {
    let Overrides {
        texts: new_texts,
        schema,
    } = *overrides;
    let walker = walkdir::WalkDir::new(from)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0 || !SKIPPED.contains(&entry.file_name().to_string_lossy().as_ref())
        });
    for entry in walker {
        let entry = entry.map_err(std::io::Error::other)?;
        let relative = entry
            .path()
            .strip_prefix(from)
            .map_err(std::io::Error::other)?;
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        let in_module_dir = relative.starts_with("cue.mod");
        let is_cue = relative.extension().is_some_and(|ext| ext == "cue");
        if !(in_module_dir || is_cue) {
            // Files that CUE embeds are read from the scratch copy. The evaluator
            // refuses an embedded file that is a link out of the module, so
            // this is a hard link where the filesystem allows one, a copy where
            // not.
            share_file(entry.path(), &target)?;
            continue;
        }
        let key = relative.to_string_lossy().replace('\\', "/");
        if schema.is_some() && key == "cue.mod/module.cue" {
            let text = std::fs::read_to_string(entry.path())?;
            std::fs::write(&target, module::without_dependency(&text))?;
            continue;
        }
        match new_texts.get(&key) {
            Some(text) => std::fs::write(&target, text)?,
            None => {
                std::fs::copy(entry.path(), &target)?;
            }
        }
    }
    if let Some(schema) = schema {
        let vendored = to.join("cue.mod/pkg/github.com/cuenv/cuenv");
        for package in ["schema", "contrib"] {
            copy_cue_tree(&schema.join(package), &vendored.join(package))?;
        }
    }
    Ok(())
}

pub(super) fn copy_cue_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in walkdir::WalkDir::new(from) {
        let entry = entry.map_err(std::io::Error::other)?;
        let relative = entry
            .path()
            .strip_prefix(from)
            .map_err(std::io::Error::other)?;
        let target = to.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if relative.extension().is_some_and(|ext| ext == "cue") {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn share_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(|_| ()))
}
