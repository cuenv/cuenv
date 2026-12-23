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

/// A secret resolver that runs a program (`exec`, `onepassword`).
///
/// Wherever one appears: a `vars` entry, a consumer's own `env`, or anywhere
/// inside `infrastructure` (state credentials, provider or resource
/// arguments, write-only arguments).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretResolverRun {
    /// Where it was found: `"vars.NPM_TOKEN"`, `"task build env.NPM_TOKEN"`,
    /// `"infrastructure.state.s3.secretAccessKey"`, and the like.
    pub location: String,
    /// `"exec"` or `"onepassword"`.
    pub resolver: String,
    /// How the secret is found: a command line or a reference.
    pub reference: String,
    /// The program and arguments it runs, when they are known literally
    /// (`exec`); `None` for `onepassword`, which runs the `op` CLI
    /// internally rather than naming a command line in CUE.
    pub launch: Option<Launch>,
}

/// A secret set directly on one consumer's own `env`.
///
/// Not tied to any `vars` entry (an empty `from` in `cuenv_core::pulls`), so
/// it reaches the consumer the same way a `vars`-sourced one does but is
/// invisible to the `vars` section.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSecret {
    /// The consumer whose own `env` sets it.
    pub consumer: PulledBy,
    /// The variable name as the consumer sees it.
    pub variable: String,
    /// `exec`, `onepassword`, `infisical`, `aws`, `gcp`, `vault`, ...
    pub resolver: String,
    /// How the secret is found: a command line, a reference, an id.
    pub reference: String,
}

/// A secret found anywhere inside `infrastructure` (state credentials, a
/// provider or resource argument, a write-only argument), by its location.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfrastructureSecret {
    /// Dot-separated path from `infrastructure`, e.g.
    /// `"infrastructure.state.s3.secretAccessKey"`.
    pub location: String,
    /// `exec`, `onepassword`, `infisical`, `aws`, `gcp`, `vault`, ...
    pub resolver: String,
    /// How the secret is found: a command line, a reference, an id.
    pub reference: String,
}

/// How a remote cache authenticates, named rather than valued: an
/// environment variable, a header plus environment variable, or a
/// credential-helper program this project can launch.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCacheEntry {
    /// The cache endpoint.
    pub endpoint: String,
    /// `"bearerTokenEnv"`, `"header"` or `"credentialHelper"`.
    pub kind: &'static str,
    /// The environment variable name, header name and variable, or helper
    /// program.
    pub detail: String,
    /// Whether this runs a program (a credential helper), rather than only
    /// naming a host environment variable.
    pub runs_a_program: bool,
}

/// A file found under one of the project's `scriptDirs`, with its content
/// hash so a change is visible without printing the file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptFileEntry {
    /// The script's name (how `scripts.<name>` refers to it).
    pub name: String,
    /// Relative to the project directory.
    pub file: String,
    /// `sha256:` followed by the file's digest.
    pub sha256: String,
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
    /// Secret resolvers that run a program, wherever they appear.
    pub secret_resolvers: Vec<SecretResolverRun>,
    /// Secrets set directly on a consumer's own `env`, not tied to any
    /// `vars` entry.
    pub direct_secrets: Vec<DirectSecret>,
    /// Secrets found anywhere inside `infrastructure`: state credentials,
    /// provider or resource arguments, write-only arguments. Includes ones
    /// also reached through `infrastructure.env` and shown under `vars`;
    /// this section answers "wherever they appear".
    pub infrastructure_secrets: Vec<InfrastructureSecret>,
    /// Infrastructure providers pinned in `cuenv.lock`.
    pub providers: Vec<ProviderEntry>,
    /// One line naming the runtime (`nix flake .`, `devenv`, a container
    /// image, ...), if the project declares one.
    pub runtime: Option<String>,
    /// How the project's remote cache authenticates, if it declares one.
    pub remote_cache: Option<RemoteCacheEntry>,
    /// Files found under the project's `scriptDirs`, with their content
    /// hash.
    pub scripts: Vec<ScriptFileEntry>,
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
    /// What this project declares that `cuenv audit` cannot show in v1, so a
    /// reader is told here rather than only in the docs. Formatters,
    /// codegen's own commands, release and publish commands, and CI
    /// pipeline contributors (injected after evaluation, by
    /// `ContributorEngine` or the CI compiler, so never present in the
    /// evaluated CUE `cuenv audit` reads).
    pub not_modeled: Vec<String>,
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
