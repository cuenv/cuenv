//! Say what replaced a form that 1.0 removed when evaluating it fails.
//!
//! The schema rejects every removed form, so CUE reports a conflict such as
//! `scriptDirs: conflicting values struct and list` that does not say what to
//! write instead. When an evaluation has failed, and only then, the failure is
//! checked against the removed forms and the matching rewrite is appended to
//! it. A project that evaluates pays nothing.

use std::path::Path;

use cuenv_core::Error;
use cuenv_core::error::EvalError;

/// How a removed form shows in the failure, and what replaced it.
struct RemovedForm {
    /// Whether the failure, and the source files it names, show the form.
    shown_by: fn(&Evidence<'_>) -> bool,
    /// What to write instead.
    rewrite: &'static str,
}

/// What a failed evaluation has to say about the project.
struct Evidence<'a> {
    /// The message CUE reported.
    message: &'a str,
    /// The text of the source files the message names, read when a form
    /// leaves no trace in the message itself.
    sources: Vec<String>,
}

/// The names `{ value, policies }` took its allowlists from.
const POLICY_FIELDS: [&str; 3] = ["allowTasks", "allowExec", "allowInfrastructure"];

/// The fields a `#TaskFilter` context set.
const TASK_FILTER_FIELDS: [&str; 3] = ["name", "command", "labels"];

const REMOVED_FORMS: [RemovedForm; 3] = [
    RemovedForm {
        shown_by: names_a_policy,
        rewrite: "`{ value, policies }` (`allowTasks`, `allowExec`, `allowInfrastructure`) was \
                  removed in 1.0: a variable reaches only the consumers that name it in their own \
                  `env` (`NAME: vars.NAME`), so there is no allowlist to write",
    },
    RemovedForm {
        shown_by: has_a_script_dir_list,
        rewrite: "`scriptDirs` is a map keyed by directory in 1.0, not a list of `{ path }` \
                  entries: write `scriptDirs: \"scripts\": { env: { NAME: vars.NAME } }`",
    },
    RemovedForm {
        shown_by: has_a_task_filter,
        rewrite: "`#TaskFilter` (`name`, `command`, `labels`) was removed in 1.0: a context \
                  matches the facts of an invocation (`schema.#When`: `consumer`, `exec`, \
                  `infrastructure`, `ci`, `host`, ...), and a task takes a value by naming it in \
                  its own `env`",
    },
];

/// `error`, with the rewrite of each removed form it shows appended.
///
/// Any error that is not a failed CUE evaluation, and one that shows no
/// removed form, is returned unchanged. `module_root` is where the files the
/// message names are looked up.
pub(super) fn explain_removed_forms(module_root: Option<&Path>, error: Error) -> Error {
    let Error::Eval(EvalError::CueParse {
        path,
        src,
        span,
        mut message,
        suggestions,
        failures,
    }) = error
    else {
        return error;
    };
    let evidence = Evidence {
        message: &message,
        sources: module_root
            .map(|root| named_sources(root, &message))
            .unwrap_or_default(),
    };
    let rewrites = REMOVED_FORMS
        .iter()
        .filter(|form| (form.shown_by)(&evidence))
        .map(|form| form.rewrite)
        .collect::<Vec<_>>();
    if !rewrites.is_empty() {
        message.push_str("\n\nThis project uses a form removed in 1.0:");
        for rewrite in rewrites {
            message.push_str("\n  - ");
            message.push_str(rewrite);
        }
        message.push_str("\n`cuenv migrate env` rewrites a project.");
    }
    EvalError::CueParse {
        path,
        src,
        span,
        message,
        suggestions,
        failures,
    }
    .into()
}

/// The text of each `.cue` file CUE names in `message` as `./file:line:column`,
/// relative to `module_root`.
fn named_sources(module_root: &Path, message: &str) -> Vec<String> {
    let mut files = message
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("./"))
        .filter_map(|position| position.split(':').next())
        .filter(|file| {
            Path::new(file)
                .extension()
                .is_some_and(|extension| extension == "cue")
        })
        .collect::<Vec<_>>();
    files.sort_unstable();
    files.dedup();
    files
        .into_iter()
        .filter_map(|file| std::fs::read_to_string(module_root.join(file)).ok())
        .collect()
}

/// Whether a variable is written as `{ value, policies }`: the schema rejects
/// the `value` or `policies` of a secret outright, and any other value
/// leaves `allowTasks`, `allowExec` or `allowInfrastructure` in a file the
/// failure names.
fn names_a_policy(evidence: &Evidence<'_>) -> bool {
    error_lines(evidence.message).any(|line| {
        [".value: explicit error", ".policies: explicit error"]
            .iter()
            .any(|rejected| line.contains(rejected))
    }) || evidence.sources.iter().any(|source| {
        POLICY_FIELDS.iter().any(|field| {
            source
                .match_indices(field)
                .any(|(start, _)| source[start + field.len()..].trim_start().starts_with(':'))
        })
    })
}

/// The errors CUE reported, each without the `.:` and `│` that frame it.
fn error_lines(message: &str) -> impl Iterator<Item = &str> {
    message
        .lines()
        .map(|line| line.trim_start_matches(['│', ' ', '.', ':']))
}

/// Whether `scriptDirs` was written as a list.
fn has_a_script_dir_list(evidence: &Evidence<'_>) -> bool {
    error_lines(evidence.message)
        .any(|line| line.starts_with("scriptDirs: conflicting values struct and list"))
}

/// Whether a context sets a field of `#TaskFilter`, or names the definition.
fn has_a_task_filter(evidence: &Evidence<'_>) -> bool {
    error_lines(evidence.message).any(|line| {
        if line.starts_with("contexts.") && line.contains("undefined field '#TaskFilter'") {
            return true;
        }
        let Some((path, _)) = line.split_once(": field not allowed") else {
            return false;
        };
        let mut segments = path.split('.');
        segments.next() == Some("contexts")
            && segments.next().is_some()
            && segments
                .next()
                .is_some_and(|field| TASK_FILTER_FIELDS.contains(&field))
            && segments.next().is_none()
    })
}

#[cfg(test)]
#[path = "removed_forms_tests.rs"]
mod tests;
