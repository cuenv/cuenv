//! Render an [`AuditReport`] as the text `cuenv audit` prints by default.

use std::fmt::Write;

use super::model::{AuditReport, Launch, NotEvaluated, ProjectAudit, VarSource};

#[must_use]
pub fn render_text(report: &AuditReport) -> String {
    let mut out = String::new();
    for project in &report.evaluated {
        render_project(&mut out, project);
    }
    for not_evaluated in &report.not_evaluated {
        render_not_evaluated(&mut out, not_evaluated);
    }
    out
}

fn render_project(out: &mut String, project: &ProjectAudit) {
    let _ = writeln!(out, "{} ({})", project.name, project.path);

    if !project.vars.is_empty() {
        let _ = writeln!(out, "  vars:");
        for var in &project.vars {
            let _ = writeln!(out, "    {}:", var.name);
            for scoped in &var.values {
                let _ = writeln!(
                    out,
                    "      {}: {}",
                    scoped.scope,
                    describe_source(&scoped.source)
                );
            }
            if var.reached_by.is_empty() {
                let _ = writeln!(out, "      reached by: nothing");
            } else {
                let receivers: Vec<String> = var
                    .reached_by
                    .iter()
                    .map(|pulled| format!("{} {}", pulled.kind, pulled.name))
                    .collect();
                let _ = writeln!(out, "      reached by: {}", receivers.join(", "));
            }
        }
    }

    let runnable = &project.runnable;
    if !runnable.tasks.is_empty() {
        let _ = writeln!(out, "  tasks:");
        for task in &runnable.tasks {
            let _ = writeln!(out, "    {}: {}", task.name, describe_launch(&task.launch));
        }
    }
    if !runnable.services.is_empty() {
        let _ = writeln!(out, "  services:");
        for service in &runnable.services {
            let _ = writeln!(
                out,
                "    {}: {}",
                service.name,
                describe_launch(&service.launch)
            );
        }
    }
    if !runnable.hooks.is_empty() {
        let approved = match runnable.hooks_approved {
            Some(true) => "approved",
            Some(false) => "NOT approved",
            None => "unknown",
        };
        let _ = writeln!(out, "  hooks ({approved}):");
        for hook in &runnable.hooks {
            let _ = writeln!(
                out,
                "    {} {}: {}",
                hook.when,
                hook.name,
                describe_launch(&hook.launch)
            );
        }
    }
    if !runnable.secret_resolvers.is_empty() {
        let _ = writeln!(out, "  secret resolvers that run a program:");
        for run in &runnable.secret_resolvers {
            let detail = run.launch.as_ref().map_or_else(
                || format!("{} ({})", run.reference, run.resolver),
                describe_launch,
            );
            let _ = writeln!(out, "    {}: {detail}", run.location);
        }
    }
    if !runnable.direct_secrets.is_empty() {
        let _ = writeln!(
            out,
            "  secrets set directly on a consumer's own env (not tied to vars):"
        );
        for direct in &runnable.direct_secrets {
            let _ = writeln!(
                out,
                "    {} {} env.{}: {} secret: {}",
                direct.consumer.kind,
                direct.consumer.name,
                direct.variable,
                direct.resolver,
                direct.reference
            );
        }
    }
    if !runnable.infrastructure_secrets.is_empty() {
        let _ = writeln!(out, "  secrets inside infrastructure:");
        for secret in &runnable.infrastructure_secrets {
            let _ = writeln!(
                out,
                "    {}: {} secret: {}",
                secret.location, secret.resolver, secret.reference
            );
        }
    }
    if !runnable.providers.is_empty() {
        let _ = writeln!(out, "  infrastructure providers (pinned in cuenv.lock):");
        for provider in &runnable.providers {
            let _ = writeln!(out, "    {} {}", provider.source, provider.version);
        }
    }
    if let Some(runtime) = &runnable.runtime {
        let _ = writeln!(out, "  runtime: {runtime}");
    }
    if let Some(remote_cache) = &runnable.remote_cache {
        let program = if remote_cache.runs_a_program {
            ", runs a program"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  remote cache: {} via {} {}{program}",
            remote_cache.endpoint, remote_cache.kind, remote_cache.detail
        );
    }
    if !runnable.scripts.is_empty() {
        let _ = writeln!(out, "  scriptDirs files:");
        for script in &runnable.scripts {
            let _ = writeln!(
                out,
                "    {} ({}) {}",
                script.name, script.file, script.sha256
            );
        }
    }
    if !project.automatic.is_empty() {
        let _ = writeln!(out, "  cuenv does automatically:");
        for action in &project.automatic {
            let _ = writeln!(out, "    {action}");
        }
    }
    if !project.not_modeled.is_empty() {
        let _ = writeln!(out, "  cuenv audit cannot show:");
        for item in &project.not_modeled {
            let _ = writeln!(out, "    {item}");
        }
    }
    out.push('\n');
}

fn render_not_evaluated(out: &mut String, entry: &NotEvaluated) {
    let _ = writeln!(out, "{} (not evaluated)", entry.path);
    let _ = writeln!(out, "  {}", entry.reason);
    for provider in &entry.providers_needing_sync {
        let _ = writeln!(out, "    {} {}", provider.source, provider.version);
    }
    out.push('\n');
}

fn describe_source(source: &VarSource) -> String {
    match source {
        VarSource::Literal { value } => value.clone(),
        VarSource::Passthrough { name: Some(name) } => format!("passed through as {name}"),
        VarSource::Passthrough { name: None } => "passed through".to_string(),
        VarSource::Interpolated => "interpolated".to_string(),
        VarSource::Secret {
            resolver,
            reference,
        } => format!("{resolver} secret: {reference}"),
    }
}

fn describe_launch(launch: &Launch) -> String {
    match launch {
        Launch::Command { command, args } => {
            if args.is_empty() {
                command.clone()
            } else {
                format!("{command} {}", args.join(" "))
            }
        }
        Launch::InlineScript {
            shell,
            first_line,
            lines,
            sha256,
        } => {
            let shell = shell.as_deref().unwrap_or("default shell");
            format!("inline {shell} script, {lines} lines, starts \"{first_line}\" ({sha256})")
        }
        Launch::ScriptFile { file } => file.clone(),
    }
}
