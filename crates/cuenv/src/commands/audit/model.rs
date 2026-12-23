//! The read-only inventory `cuenv audit` reports: what a project's `vars`
//! hold and who receives them, what it can run, and what cuenv does by
//! itself. No value here is ever a resolved secret.

use serde::Serialize;

use cuenv_core::pulls::ConsumerName;

/// How a `vars` entry, or one of a `#Scoped` value's keys, is set.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum VarSource {
    /// A literal string, integer or boolean.
    Literal {
        /// The value, as text.
        value: String,
    },
    /// A host environment variable, read at run time.
    Passthrough {
        /// The host variable name, if it differs from the `vars` name.
        name: Option<String>,
    },
    /// Literal parts and secrets joined together.
    Interpolated,
    /// A secret: never the value itself, only its resolver and reference.
    Secret {
        /// `exec`, `onepassword`, `infisical`, `aws`, `gcp`, `vault`, ...
        resolver: String,
        /// How the secret is found: a command line, a reference, an id.
        reference: String,
    },
}

/// One `vars` entry's value, labelled by the `#Scoped` key it belongs to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedSource {
    /// `"default"`, a declared environment, or a context name.
    pub scope: String,
    /// How this value is set.
    pub source: VarSource,
}

/// A `vars` entry and who receives it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VarEntry {
    /// The `vars` key.
    pub name: String,
    /// Its value, once per `#Scoped` key (one row, `scope: "default"`, for a
    /// value that is not scoped at all).
    pub values: Vec<ScopedSource>,
    /// The consumers whose own `env` pulls this entry, sorted. Empty means
    /// nothing declared in this project receives it.
    pub reached_by: Vec<PulledBy>,
}

/// One consumer that receives a `vars` entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PulledBy {
    /// `"task"`, `"service"`, `"exec"`, `"shell"` or `"infrastructure"`.
    pub kind: &'static str,
    /// The consumer's name; empty for the shell and infrastructure.
    pub name: String,
}

impl From<ConsumerName> for PulledBy {
    fn from(consumer: ConsumerName) -> Self {
        Self {
            kind: consumer.kind.label(),
            name: consumer.name,
        }
    }
}

/// A command a task, hook or service runs, or a script file it runs instead.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Launch {
    /// A program and its arguments.
    Command {
        /// The program.
        command: String,
        /// Its arguments.
        args: Vec<String>,
    },
    /// An inline script body, shown by its first line, line count and sha256
    /// so its content is visible without printing all of it.
    InlineScript {
        /// The interpreter, if named.
        shell: Option<String>,
        /// The body's first line.
        first_line: String,
        /// How many lines the body has.
        lines: usize,
        /// `sha256:` followed by the body's digest.
        sha256: String,
    },
    /// A file found under one of the project's `scriptDirs`.
    ScriptFile {
        /// Relative to the project directory.
        file: String,
    },
}

/// A task, in the form the task graph names it (`deploy.staging`,
/// `release[0]`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskEntry {
    /// The task's graph name.
    pub name: String,
    /// What it runs.
    pub launch: Launch,
}

/// A service, by name.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEntry {
    /// The service's name.
    pub name: String,
    /// What it runs.
    pub launch: Launch,
}

/// A hook, by its kind and name.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEntry {
    /// `"onEnter"`, `"onExit"` or `"prePush"`.
    pub when: &'static str,
    /// The hook's name.
    pub name: String,
    /// What it runs.
    pub launch: Launch,
}

/// An infrastructure provider this project's `cuenv.lock` pins, whether or
/// not anything imports its generated types.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEntry {
    /// `registry.terraform.io/hashicorp/random`, for example.
    pub source: String,
    /// The pinned version.
    pub version: String,
}

/// A secret resolver that runs a program, wherever one appears (`vars`, a
/// write-only infrastructure argument, state credentials).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretResolverRun {
    /// Where it was found (a `vars` entry's name, or a description for state
    /// credentials and the like).
    pub for_variable: String,
    /// The program and arguments it runs.
    pub launch: Launch,
}

/// What a project can run, grouped the way section B of the plan lists it.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Runnable {
    /// Every task, in graph order.
    pub tasks: Vec<TaskEntry>,
    /// Every service, by name.
    pub services: Vec<ServiceEntry>,
    /// Every hook.
    pub hooks: Vec<HookEntry>,
    /// Whether `cuenv allow` has approved this project's current `onEnter`,
    /// `onExit` and `prePush` hooks to run on their own. `None` when it
    /// declares none, since approval does not apply.
    pub hooks_approved: Option<bool>,
    /// Secret resolvers that run a program (`exec`), wherever they appear.
    pub secret_resolvers: Vec<SecretResolverRun>,
    /// Infrastructure providers pinned in `cuenv.lock`.
    pub providers: Vec<ProviderEntry>,
    /// One line naming the runtime (`nix flake .`, `devenv`, a container
    /// image, ...), if the project declares one.
    pub runtime: Option<String>,
}

/// One project's audit: what was found, or why it could not be evaluated.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAudit {
    /// Relative to the module root.
    pub path: String,
    /// The project's name.
    pub name: String,
    /// Its `vars`, and who receives each one.
    pub vars: Vec<VarEntry>,
    /// What it can run.
    pub runnable: Runnable,
    /// What cuenv does by itself: `scripts.gen.cue`, codegen and `.rules.cue`
    /// resyncing. Never an infrastructure provider: since PR 906, nothing
    /// cuenv does by itself starts one any more.
    pub automatic: Vec<String>,
}

/// A project in the module that could not be evaluated, and why.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotEvaluated {
    /// Relative to the module root.
    pub path: String,
    /// Why evaluation was not attempted, or failed.
    pub reason: String,
    /// Providers pinned in `cuenv.lock` that this project imports but whose
    /// generated types are missing or stale, read from the lock alone.
    pub providers_needing_sync: Vec<ProviderEntry>,
}

/// The whole report: one document, every project of the scope audited.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditReport {
    /// Bumped only when this shape changes.
    pub schema_version: u32,
    /// Built directly on the 1.0 `vars`/`#Scoped` model: see the plan,
    /// section 8.
    pub model: &'static str,
    /// Projects that were evaluated.
    pub evaluated: Vec<ProjectAudit>,
    /// Projects that were not, and why.
    pub not_evaluated: Vec<NotEvaluated>,
}

impl AuditReport {
    /// A report with nothing in it yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema_version: 1,
            model: "scoped-vars",
            evaluated: Vec::new(),
            not_evaluated: Vec::new(),
        }
    }
}

impl Default for AuditReport {
    fn default() -> Self {
        Self::new()
    }
}
