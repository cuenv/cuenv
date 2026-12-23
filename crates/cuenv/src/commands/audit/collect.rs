//! Build an [`AuditReport`]'s pieces from an evaluated [`Project`]. Reads
//! only: no value here resolves a secret, spawns a process, or writes
//! anything.

use std::collections::BTreeMap;
use std::path::Path;

use sha2::{Digest, Sha256};

use cuenv_core::pulls;
use cuenv_hooks::{ApprovalManager, ApprovalStatus, check_approval_status};
use cuenv_manifest::environment::{EnvValue, EnvValueSimple};
use cuenv_manifest::hook::{Hook, Hooks};
use cuenv_manifest::manifest::{Entrypoint, Project, Runtime, Service};
use cuenv_manifest::scoped::ScopedValue;
use cuenv_manifest::secrets::Secret;
use cuenv_manifest::tasks::Task;

use super::model::{
    HookEntry, Launch, ProviderEntry, PulledBy, Runnable, ScopedSource, ServiceEntry, TaskEntry,
    VarEntry, VarSource,
};

/// `project`'s `vars`, each with who receives it.
#[must_use]
pub fn collect_vars(project: &Project) -> Vec<VarEntry> {
    let pulled = pulls::pulls(project);
    project
        .vars
        .iter()
        .map(|(name, value)| VarEntry {
            name: name.clone(),
            values: describe_var(value),
            reached_by: pulls::consumers_of(&pulled, name)
                .into_iter()
                .map(|(consumer, _)| PulledBy::from(consumer))
                .collect(),
        })
        .collect()
}

fn describe_var(value: &EnvValue) -> Vec<ScopedSource> {
    if let EnvValue::Scoped(scoped) = value {
        describe_scoped(scoped)
    } else {
        vec![ScopedSource {
            scope: "default".to_string(),
            source: describe_value(value),
        }]
    }
}

fn describe_scoped(scoped: &ScopedValue) -> Vec<ScopedSource> {
    let default = scoped.default.iter().map(|value| ScopedSource {
        scope: "default".to_string(),
        source: describe_simple(value),
    });
    let keyed = scoped.keys.iter().map(|(key, value)| ScopedSource {
        scope: key.clone(),
        source: describe_simple(value),
    });
    default.chain(keyed).collect()
}

fn describe_value(value: &EnvValue) -> VarSource {
    match value {
        EnvValue::WithPolicies(with) => describe_simple(&with.value),
        EnvValue::Secret(secret) => describe_secret(secret),
        EnvValue::Interpolated(_) => VarSource::Interpolated,
        EnvValue::String(text) => VarSource::Literal {
            value: text.clone(),
        },
        EnvValue::Int(number) => VarSource::Literal {
            value: number.to_string(),
        },
        EnvValue::Bool(flag) => VarSource::Literal {
            value: flag.to_string(),
        },
        EnvValue::Scoped(_) => {
            unreachable!("a #Scoped value's own keys are never themselves scoped")
        }
    }
}

fn describe_simple(value: &EnvValueSimple) -> VarSource {
    match value {
        EnvValueSimple::Secret(secret) => describe_secret(secret),
        EnvValueSimple::Interpolated(_) => VarSource::Interpolated,
        EnvValueSimple::String(text) => VarSource::Literal {
            value: text.clone(),
        },
        EnvValueSimple::Int(number) => VarSource::Literal {
            value: number.to_string(),
        },
        EnvValueSimple::Bool(flag) => VarSource::Literal {
            value: flag.to_string(),
        },
    }
}

fn describe_secret(secret: &Secret) -> VarSource {
    let reference = if secret.resolver == "exec" {
        std::iter::once(secret.command.clone())
            .chain(secret.args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ")
    } else if let Some(reference) = &secret.op_ref {
        reference.clone()
    } else {
        describe_extra(&secret.extra)
    };
    VarSource::Secret {
        resolver: secret.resolver.clone(),
        reference,
    }
}

/// Every other field of a secret of a resolver this doesn't name explicitly,
/// as `key=value`, sorted so the result is stable.
fn describe_extra(extra: &std::collections::HashMap<String, serde_json::Value>) -> String {
    let mut parts: Vec<String> = extra
        .iter()
        .filter_map(|(key, value)| {
            let shown = value
                .as_str()
                .map(str::to_string)
                .or_else(|| (value.is_number() || value.is_boolean()).then(|| value.to_string()))?;
            Some(format!("{key}={shown}"))
        })
        .collect();
    parts.sort();
    parts.join(" ")
}

/// What `project` can run: tasks, services, hooks, secret resolvers that run
/// a program, infrastructure providers `cuenv.lock` pins, and the runtime.
#[must_use]
pub fn collect_runnable(
    project: &Project,
    lockfile_providers: &BTreeMap<String, String>,
) -> Runnable {
    let tasks: Vec<TaskEntry> = pulls::leaf_tasks(project)
        .into_iter()
        .map(|(name, task)| TaskEntry {
            name,
            launch: task_launch(task),
        })
        .collect();

    let services: Vec<ServiceEntry> = project
        .services
        .iter()
        .map(|(name, service)| ServiceEntry {
            name: name.clone(),
            launch: service_launch(service),
        })
        .collect();

    let hooks = project.hooks.as_ref().map_or_else(Vec::new, collect_hooks);

    let secret_resolvers = exec_resolvers(project);

    let providers = lockfile_providers
        .iter()
        .map(|(source, version)| ProviderEntry {
            source: source.clone(),
            version: version.clone(),
        })
        .collect();

    Runnable {
        tasks,
        services,
        hooks,
        hooks_approved: None,
        secret_resolvers,
        providers,
        runtime: project.runtime.as_ref().map(describe_runtime),
    }
}

fn task_launch(task: &Task) -> Launch {
    if let Some(script) = &task.script {
        inline_script(script, task.script_shell.map(shell_name))
    } else {
        Launch::Command {
            command: task.command.clone(),
            args: task.args.clone(),
        }
    }
}

fn service_launch(service: &Service) -> Launch {
    match &service.entrypoint {
        Entrypoint::Task(task) => task_launch(task),
        Entrypoint::Script(script) => {
            inline_script(&script.script, script.script_shell.map(shell_name))
        }
        Entrypoint::Command(command) => Launch::Command {
            command: command.command.clone(),
            args: command.args.iter().map(json_arg_to_string).collect(),
        },
    }
}

/// A `Command` argument, which the manifest stores as JSON so it can hold a
/// number or bool as well as a string.
fn json_arg_to_string(value: &serde_json::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

fn collect_hooks(hooks: &Hooks) -> Vec<HookEntry> {
    let mut entries = Vec::new();
    for (when, named) in [
        ("onEnter", &hooks.on_enter),
        ("onExit", &hooks.on_exit),
        ("prePush", &hooks.pre_push),
    ] {
        let Some(named) = named else { continue };
        for (name, hook) in named {
            entries.push(HookEntry {
                when,
                name: name.clone(),
                launch: hook_launch(hook),
            });
        }
    }
    entries.sort_by(|a, b| (a.when, &a.name).cmp(&(b.when, &b.name)));
    entries
}

fn hook_launch(hook: &Hook) -> Launch {
    Launch::Command {
        command: hook.command.clone(),
        args: hook.args.clone(),
    }
}

/// Whether `cuenv allow` has approved `project_dir`'s current hooks; `None`
/// when it declares none.
///
/// # Errors
///
/// Returns an error when the approvals file exists but cannot be read.
pub async fn hooks_approved(
    project_dir: &Path,
    hooks: Option<&Hooks>,
) -> cuenv_core::Result<Option<bool>> {
    let Some(hooks) = hooks else {
        return Ok(None);
    };
    if hooks.on_enter.is_none() && hooks.on_exit.is_none() && hooks.pre_push.is_none() {
        return Ok(None);
    }
    let mut manager = ApprovalManager::with_default_file()
        .map_err(|error| cuenv_core::Error::configuration(format!("{error}")))?;
    manager
        .load_approvals()
        .await
        .map_err(|error| cuenv_core::Error::configuration(format!("{error}")))?;
    let status = check_approval_status(&manager, project_dir, Some(hooks));
    Ok(Some(matches!(status, ApprovalStatus::Approved)))
}

/// Every `exec` secret resolver, wherever `vars` or a consumer's own `env`
/// names one directly (not tied to a `vars` entry).
fn exec_resolvers(project: &Project) -> Vec<super::model::SecretResolverRun> {
    project
        .vars
        .iter()
        .flat_map(|(name, value)| {
            secrets_in_value(value)
                .into_iter()
                .filter(|secret| secret.resolver == "exec")
                .map(|secret| super::model::SecretResolverRun {
                    for_variable: name.clone(),
                    launch: Launch::Command {
                        command: secret.command.clone(),
                        args: secret.args.clone(),
                    },
                })
        })
        .collect()
}

/// Every secret a `vars` entry holds, whether it is the value itself or one
/// of a `#Scoped` value's `default`/keyed specifics.
fn secrets_in_value(value: &EnvValue) -> Vec<&Secret> {
    match value {
        EnvValue::Secret(secret) => vec![secret],
        EnvValue::WithPolicies(with) => secret_in_simple(&with.value).into_iter().collect(),
        EnvValue::Scoped(scoped) => scoped.values().filter_map(secret_in_simple).collect(),
        EnvValue::Interpolated(_) | EnvValue::String(_) | EnvValue::Int(_) | EnvValue::Bool(_) => {
            Vec::new()
        }
    }
}

fn secret_in_simple(value: &EnvValueSimple) -> Option<&Secret> {
    match value {
        EnvValueSimple::Secret(secret) => Some(secret),
        _ => None,
    }
}

fn describe_runtime(runtime: &Runtime) -> String {
    match runtime {
        Runtime::Nix(nix) => format!("nix flake {}", nix.flake),
        Runtime::Devenv(_) => "devenv".to_string(),
        Runtime::Container(container) => format!("container image {}", container.image),
        Runtime::Oci(oci) => format!(
            "OCI image(s) {}",
            oci.images
                .iter()
                .map(|image| image.image.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Runtime::Tools(_) => "tools runtime".to_string(),
    }
}

/// `ScriptShell`'s serialized (lowercase) name, since it has no `Display`.
fn shell_name(shell: cuenv_manifest::tasks::ScriptShell) -> String {
    serde_json::to_value(shell)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn inline_script(script: &str, shell: Option<String>) -> Launch {
    let first_line = script.lines().next().unwrap_or_default().to_string();
    let lines = script.lines().count();
    let mut hasher = Sha256::new();
    hasher.update(script.as_bytes());
    let digest = hasher.finalize();
    let sha256 = digest.iter().fold("sha256:".to_string(), |mut hex, byte| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    Launch::InlineScript {
        shell,
        first_line,
        lines,
        sha256,
    }
}

/// What cuenv does by itself on this project, since PR 906: never starting
/// an infrastructure provider, only resyncing generated files it already
/// manages.
#[must_use]
pub fn collect_automatic(project: &Project, raw: &serde_json::Value) -> Vec<String> {
    let mut automatic = Vec::new();
    if cuenv_core::scripts::directories(raw).is_some() {
        automatic.push("writes scripts.gen.cue from scriptDirs".to_string());
    }
    if project.codegen.is_some() {
        automatic.push("resyncs codegen outputs".to_string());
    }
    if !project.vcs.is_empty() {
        automatic.push("resyncs .rules.cue outputs".to_string());
    }
    automatic
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuenv_manifest::manifest::{Command, Entrypoint, Project, Runtime, Service};
    use cuenv_manifest::scoped::ScopedValue;
    use cuenv_manifest::tasks::ScriptShell;
    use std::collections::BTreeMap as Map;

    fn exec_secret(command: &str, args: &[&str]) -> Secret {
        Secret {
            resolver: "exec".to_string(),
            command: command.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            op_ref: None,
            extra: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn a_literal_var_describes_as_itself() {
        let source = describe_value(&EnvValue::String("hello".to_string()));
        assert_eq!(
            source,
            VarSource::Literal {
                value: "hello".to_string()
            }
        );
    }

    #[test]
    fn an_exec_secret_describes_its_command_line() {
        let source = describe_secret(&exec_secret("op", &["read", "op://vault/item"]));
        assert_eq!(
            source,
            VarSource::Secret {
                resolver: "exec".to_string(),
                reference: "op read op://vault/item".to_string(),
            }
        );
    }

    #[test]
    fn a_onepassword_secret_describes_its_reference() {
        let secret = Secret {
            resolver: "onepassword".to_string(),
            command: String::new(),
            args: vec![],
            op_ref: Some("op://vault/item/field".to_string()),
            extra: std::collections::HashMap::new(),
        };
        let source = describe_secret(&secret);
        assert_eq!(
            source,
            VarSource::Secret {
                resolver: "onepassword".to_string(),
                reference: "op://vault/item/field".to_string(),
            }
        );
    }

    #[test]
    fn a_scoped_value_expands_default_and_every_key() {
        let mut keys = Map::new();
        keys.insert(
            "production".to_string(),
            EnvValueSimple::String("https://api.example.com".to_string()),
        );
        let scoped = ScopedValue {
            default: Some(EnvValueSimple::String("http://localhost:3000".to_string())),
            keys,
        };
        let sources = describe_scoped(&scoped);
        assert_eq!(sources.len(), 2);
        assert!(sources.iter().any(|s| s.scope == "default"));
        assert!(sources.iter().any(|s| s.scope == "production"));
    }

    #[test]
    fn exec_resolvers_are_found_inside_a_scoped_default() {
        let mut project = Project::default();
        project.vars.insert(
            "NPM_TOKEN".to_string(),
            EnvValue::Scoped(Box::new(ScopedValue {
                default: Some(EnvValueSimple::Secret(exec_secret(
                    "op",
                    &["read", "op://vault/npm/token"],
                ))),
                keys: Map::new(),
            })),
        );
        let runs = exec_resolvers(&project);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].for_variable, "NPM_TOKEN");
        assert_eq!(
            runs[0].launch,
            Launch::Command {
                command: "op".to_string(),
                args: vec!["read".to_string(), "op://vault/npm/token".to_string()],
            }
        );
    }

    #[test]
    fn a_script_task_launch_hashes_its_body() {
        let task = Task {
            script: Some("set -e\necho hi".to_string()),
            script_shell: Some(ScriptShell::Bash),
            ..Task::default()
        };
        let launch = task_launch(&task);
        match launch {
            Launch::InlineScript {
                shell,
                first_line,
                lines,
                sha256,
            } => {
                assert_eq!(shell.as_deref(), Some("bash"));
                assert_eq!(first_line, "set -e");
                assert_eq!(lines, 2);
                assert!(sha256.starts_with("sha256:"));
            }
            other => panic!("expected an inline script launch, got {other:?}"),
        }
    }

    #[test]
    fn a_command_task_launch_is_its_command_and_args() {
        let task = Task {
            command: "echo".to_string(),
            args: vec!["hi".to_string()],
            ..Task::default()
        };
        assert_eq!(
            task_launch(&task),
            Launch::Command {
                command: "echo".to_string(),
                args: vec!["hi".to_string()],
            }
        );
    }

    #[test]
    fn a_service_command_entrypoint_launches_its_command() {
        let service = Service {
            entrypoint: Entrypoint::Command(Command {
                command: "nginx".to_string(),
                args: vec![serde_json::json!("-g"), serde_json::json!("daemon off;")],
            }),
            ..Service::default()
        };
        assert_eq!(
            service_launch(&service),
            Launch::Command {
                command: "nginx".to_string(),
                args: vec!["-g".to_string(), "daemon off;".to_string()],
            }
        );
    }

    #[test]
    fn hooks_are_sorted_by_when_then_name() {
        let mut hooks = Hooks::default();
        let mut on_enter = std::collections::HashMap::new();
        on_enter.insert(
            "zebra".to_string(),
            Hook {
                order: 0,
                propagate: false,
                command: "echo".to_string(),
                args: vec![],
                dir: None,
                inputs: vec![],
                source: None,
            },
        );
        on_enter.insert(
            "apple".to_string(),
            Hook {
                order: 0,
                propagate: false,
                command: "echo".to_string(),
                args: vec![],
                dir: None,
                inputs: vec![],
                source: None,
            },
        );
        hooks.on_enter = Some(on_enter);
        let entries = collect_hooks(&hooks);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "apple");
        assert_eq!(entries[1].name, "zebra");
    }

    #[test]
    fn describe_runtime_names_each_kind() {
        assert!(
            describe_runtime(&Runtime::Devenv(cuenv_manifest::manifest::DevenvRuntime {
                path: ".".to_string(),
            }))
            .contains("devenv")
        );
    }
}
