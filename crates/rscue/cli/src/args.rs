//! Clap-derived CLI argument definitions matching Go `cue` CLI conventions.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use rscue_export::ExportFormat;
use rscue_loader::modedit::ModuleEdit;

pub(crate) mod mod_compat;
pub(crate) use mod_compat::{pflag_bool, try_parse_mod};

/// Output encoding accepted by `--out`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum OutputFormatArg {
    /// The cue variant.
    Cue,
    /// The json variant.
    Json,
    #[value(alias = "yml")]
    /// The yaml variant.
    Yaml,
    #[value(alias = "txt")]
    /// The text variant.
    Text,
}

impl From<OutputFormatArg> for ExportFormat {
    #[inline]
    fn from(arg: OutputFormatArg) -> Self {
        match arg {
            OutputFormatArg::Cue => Self::Cue,
            OutputFormatArg::Json => Self::Json,
            OutputFormatArg::Yaml => Self::Yaml,
            OutputFormatArg::Text => Self::Text,
        }
    }
}

/// Top-level `rscue` CLI parser.
#[derive(Clone, Debug, Parser, PartialEq, Eq)]
#[command(
    name = "rscue",
    version = env!("CARGO_PKG_VERSION"),
    about = "Fast CUE evaluator, exporter, and validator in Rust",
    disable_version_flag = true
)]
pub struct Cli {
    /// Print all available errors instead of stopping early.
    #[arg(short = 'E', long = "all-errors", global = true)]
    pub all_errors: bool,

    /// Change working directory before running command.
    #[arg(short = 'C', long = "chdir", global = true, value_name = "DIR")]
    pub chdir: Option<PathBuf>,

    #[command(subcommand)]
    /// The command.
    pub command: Command,
}

/// Supported CLI subcommands.
#[derive(Clone, Debug, Subcommand, PartialEq, Eq)]
pub enum Command {
    /// Evaluate, validate, and print a CUE configuration.
    Eval(EvalArgs),
    /// Evaluate a configuration and export concrete data (JSON by default).
    Export(ExportArgs),
    /// Validate CUE configurations and data files.
    Vet(VetArgs),
    /// Print `rscue` version and build metadata.
    Version(VersionArgs),
    /// Log into a CUE registry.
    Login(LoginArgs),
    /// Module maintenance.
    Mod(ModArgs),
}

/// Arguments for `rscue mod`.
#[derive(Clone, Debug, Args, PartialEq, Eq)]
pub struct ModArgs {
    #[command(subcommand)]
    /// The command.
    pub command: ModCommand,
}

/// `rscue mod` subcommands.
#[derive(Clone, Debug, Subcommand, PartialEq, Eq)]
pub enum ModCommand {
    /// Edit cue.mod/module.cue.
    Edit(ModEditArgs),
    /// Fix a legacy cue.mod/module.cue file.
    Fix,
    /// Add and upgrade module dependencies.
    Get(ModGetArgs),
    /// Initialize a new module in the current directory.
    #[command(args_override_self = true)]
    Init(ModInitArgs),
    /// Mirror module content between registries.
    #[command(args_override_self = true)]
    Mirror(ModMirrorArgs),
    /// Publish the current module to a registry.
    #[command(args_override_self = true)]
    Publish(ModPublishArgs),
    /// Show how module paths resolve to registry references.
    #[command(args_override_self = true)]
    Resolve(ModResolveArgs),
    /// Download and tidy module dependencies.
    #[command(args_override_self = true)]
    Tidy(ModTidyArgs),
}

/// Ordered editing operations for `rscue mod edit`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
pub struct ModEditArgs {
    // The compatibility parser validates and appends edits as it encounters each flag.
    #[arg(skip)]
    /// The edits.
    pub edits: Vec<ModuleEdit>,
}

/// Arguments for `rscue mod get <module>[@version] ...`.
#[derive(Clone, Debug, Args, PartialEq, Eq)]
pub struct ModGetArgs {
    #[arg(required = true)]
    /// The args.
    pub args: Vec<String>,
}

/// Arguments for `rscue mod mirror [module...]`.
#[derive(Clone, Debug, Args, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct ModMirrorArgs {
    /// The modules.
    pub modules: Vec<String>,

    #[arg(
        short = 'a',
        long = "all-versions",
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    /// The all versions.
    pub all_versions: bool,

    #[arg(
        short = 'n',
        long = "dry-run",
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    /// The dry run.
    pub dry_run: bool,

    #[arg(
        short = 'm',
        long = "mod",
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    /// The use mod.
    pub use_mod: bool,

    #[arg(
        long = "no-deps",
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    /// The no deps.
    pub no_deps: bool,

    #[arg(long)]
    /// The from.
    pub from: Option<String>,

    #[arg(long)]
    /// The to.
    pub to: Option<String>,
}

/// Arguments for `rscue mod publish <version>`.
#[derive(Clone, Debug, Args, PartialEq, Eq)]
pub struct ModPublishArgs {
    /// The version.
    pub version: String,

    #[arg(
        short = 'n',
        long,
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    /// The dry run.
    pub dry_run: bool,

    /// Print publish information as JSON (implies dry run).
    #[arg(
        long,
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    pub json: bool,

    /// Write an OCI image layout to this directory (implies dry run).
    #[arg(long)]
    pub out: Option<String>,
}

/// Arguments for `rscue mod init [module]`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
pub struct ModInitArgs {
    /// Module path; `cue.example` when omitted. Counted by the command, as in Go `cue`.
    pub args: Vec<String>,

    /// Kept for compatibility with Go `cue`; it has no effect.
    #[arg(
        short = 'f',
        long,
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    pub force: bool,

    /// Source kind (`git` or `self`) recorded in the module file.
    #[arg(long, default_value = "")]
    pub source: String,

    /// Language version recorded in the module file; `current` is this build's.
    #[arg(long = "language-version", default_value = "current")]
    pub language_version: String,
}

/// Arguments for `rscue mod resolve [module[@version] ...]`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
pub struct ModResolveArgs {
    /// Module paths, optionally with a version; `.` (the default) is the current module.
    pub args: Vec<String>,

    /// Resolve every dependency of the current module.
    #[arg(
        long,
        action = clap::ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        default_value = "false",
        value_parser = pflag_bool
    )]
    pub deps: bool,
}

/// Arguments for `rscue mod tidy`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
pub struct ModTidyArgs {
    /// Check for tidiness after fetching dependencies.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true", value_name = "BOOL")]
    pub check: Option<String>,

    /// Update only cue.mod/local-module.cue.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true", value_name = "BOOL")]
    pub local_only: Option<String>,

    /// Count unexpected arguments in the command to match Go's error.
    #[arg(hide = true)]
    pub args: Vec<String>,
}

/// Arguments for `rscue login`.
#[derive(Clone, Default, Args, PartialEq, Eq)]
#[command(
    long_about = "Log into a CUE registry via the OAuth 2.0 Device Authorization Grant.
Without an argument, CUE_REGISTRY is used if it points to a single registry.

Use the --token flag to provide a token generated via the web interface,
removing the need for a human to interact with the OAuth device flow.

Once the authorization is successful, a token is stored in a logins.json file
inside $CUE_CONFIG_DIR; see 'cue help environment'."
)]
pub struct LoginArgs {
    /// Registry to log into, in `CUE_REGISTRY` syntax.
    pub registry: Option<String>,

    /// Provide an access token rather than starting the OAuth device flow.
    #[arg(long)]
    pub token: Option<String>,
}

/// The token is a credential, so it is never printed.
impl std::fmt::Debug for LoginArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginArgs")
            .field("registry", &self.registry)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Arguments for `rscue eval`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct EvalArgs {
    /// Evaluate only these CUE expressions (repeatable).
    #[arg(short = 'e', long = "expression", value_name = "EXPR")]
    pub expressions: Vec<String>,

    /// Set the value of a `@tag(...)` field (`key=val` or `key`).
    #[arg(short = 't', long = "inject", value_name = "TAG")]
    pub inject: Vec<String>,

    /// Inject system variables (`os`, `arch`, `cwd`, `username`, `hostname`, `rand`) in tags.
    #[arg(short = 'T', long = "inject-vars")]
    pub inject_vars: bool,

    /// Output format (`cue`, `json`, `yaml`, `text`).
    #[arg(
        long = "out",
        value_name = "FMT",
        default_value = "cue",
        ignore_case = true
    )]
    pub out: Option<OutputFormatArg>,

    /// Show optional and hidden fields as well as definitions.
    #[arg(short = 'a', long = "all")]
    pub all: bool,

    /// Require the evaluation to be concrete.
    #[arg(
        short = 'c',
        long = "concrete",
        value_name = "BOOL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    pub concrete: Option<bool>,

    /// Expression to select schema for evaluating values in non-CUE files.
    #[arg(short = 'd', long = "schema", value_name = "SCHEMA")]
    pub schemas: Vec<String>,

    /// Display hidden fields (`_foo`).
    #[arg(short = 'H', long = "show-hidden")]
    pub show_hidden: bool,

    /// Display optional fields (`foo?`).
    #[arg(short = 'O', long = "show-optional")]
    pub show_optional: bool,

    /// Display field and struct attributes (`@attr(...)`).
    #[arg(short = 'A', long = "show-attributes")]
    pub show_attributes: bool,

    /// Output file path or `-` for stdout.
    #[arg(short = 'o', long = "outfile", value_name = "PATH")]
    pub outfile: Option<PathBuf>,

    /// Package name for non-CUE files and CUE output.
    #[arg(short = 'p', long = "package", value_name = "PKG")]
    pub package: Option<String>,

    /// Include `*_test.cue` files when loading packages.
    #[arg(long = "tests")]
    pub tests: bool,

    /// Include `*_tool.cue` files when loading packages.
    #[arg(long = "tools")]
    pub tools: bool,

    /// Input targets (packages, directories, `.cue`, `.json`, `.yaml` files; defaults to `.`).
    #[arg(value_name = "INPUTS")]
    pub inputs: Vec<String>,
}

impl EvalArgs {
    /// Returns the resolved output format (`cue` by default).
    #[inline]
    pub fn output_format(&self) -> ExportFormat {
        self.out.map_or(ExportFormat::Cue, ExportFormat::from)
    }

    /// Returns whether `-c` / `--concrete` is enabled.
    #[inline]
    #[must_use]
    pub fn is_concrete(&self) -> bool {
        self.concrete.unwrap_or(false)
    }
}

/// Arguments for `rscue export`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
pub struct ExportArgs {
    /// Output format (`json` default, `yaml`, `cue`, `text`).
    #[arg(
        long = "out",
        value_name = "FMT",
        default_value = "json",
        ignore_case = true
    )]
    pub out: Option<OutputFormatArg>,

    /// Use Go-style HTML escaping (`<`, `>`, `&`, `\u2028`, `\u2029`) in JSON output.
    #[arg(
        long = "escape",
        value_name = "BOOL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    pub escape: Option<bool>,

    /// Emit compact single-line JSON instead of 4-space pretty-printed JSON.
    #[arg(long = "compact")]
    pub compact: bool,

    /// Export only these CUE expressions (repeatable).
    #[arg(short = 'e', long = "expression", value_name = "EXPR")]
    pub expressions: Vec<String>,

    /// Set the value of a `@tag(...)` field (`key=val` or `key`).
    #[arg(short = 't', long = "inject", value_name = "TAG")]
    pub inject: Vec<String>,

    /// Inject system variables in tags.
    #[arg(short = 'T', long = "inject-vars")]
    pub inject_vars: bool,

    /// Output file path or `-` for stdout.
    #[arg(short = 'o', long = "outfile", value_name = "PATH")]
    pub outfile: Option<PathBuf>,

    /// Package name for non-CUE files.
    #[arg(short = 'p', long = "package", value_name = "PKG")]
    pub package: Option<String>,

    /// Expression to select schema for evaluating values in non-CUE files.
    #[arg(short = 'd', long = "schema", value_name = "SCHEMA")]
    pub schemas: Vec<String>,

    /// Include `*_test.cue` files when loading packages.
    #[arg(long = "tests")]
    pub tests: bool,

    /// Include `*_tool.cue` files when loading packages.
    #[arg(long = "tools")]
    pub tools: bool,

    /// Input targets (defaults to `.`).
    #[arg(value_name = "INPUTS")]
    pub inputs: Vec<String>,
}

impl ExportArgs {
    /// Returns the resolved output format (`json` by default).
    #[inline]
    pub fn output_format(&self) -> ExportFormat {
        self.out.map_or(ExportFormat::Json, ExportFormat::from)
    }

    /// Returns whether `--escape` is enabled.
    #[inline]
    #[must_use]
    pub fn escape_html(&self) -> bool {
        self.escape.unwrap_or(false)
    }
}

/// Arguments for `rscue vet`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
pub struct VetArgs {
    /// Require the evaluation to be concrete (`-c=false` allows incomplete instances).
    #[arg(
        short = 'c',
        long = "concrete",
        value_name = "BOOL",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true"
    )]
    pub concrete: Option<bool>,

    /// Expression to select schema for validating non-CUE data files (repeatable).
    #[arg(short = 'd', long = "schema", value_name = "SCHEMA")]
    pub schemas: Vec<String>,

    /// Set the value of a `@tag(...)` field (`key=val` or `key`).
    #[arg(short = 't', long = "inject", value_name = "TAG")]
    pub inject: Vec<String>,

    /// Inject system variables in tags.
    #[arg(short = 'T', long = "inject-vars")]
    pub inject_vars: bool,

    /// Package name for non-CUE files.
    #[arg(short = 'p', long = "package", value_name = "PKG")]
    pub package: Option<String>,

    /// Include `*_test.cue` files when loading packages.
    #[arg(long = "tests")]
    pub tests: bool,

    /// Include `*_tool.cue` files when loading packages.
    #[arg(long = "tools")]
    pub tools: bool,

    /// Input targets (defaults to `.`).
    #[arg(value_name = "INPUTS")]
    pub inputs: Vec<String>,
}

/// Arguments for `rscue version`.
#[derive(Clone, Debug, Default, Args, PartialEq, Eq)]
pub struct VersionArgs {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_eval_flags_and_defaults() {
        let cli = Cli::try_parse_from(["rscue", "eval"]).unwrap();
        assert!(!cli.all_errors);
        assert_eq!(cli.chdir, None);
        let Command::Eval(args) = cli.command else {
            panic!("expected eval");
        };
        assert_eq!(args.output_format(), ExportFormat::Cue);
        assert!(!args.is_concrete());
        assert_eq!(args.inputs, [] as [std::string::String; 0]);

        let cli_full = Cli::try_parse_from([
            "rscue",
            "eval",
            "-e",
            "a",
            "--expression",
            "b.c",
            "-t",
            "env=prod",
            "-t",
            "debug",
            "-T",
            "--out",
            "json",
            "-a",
            "-c",
            "-d",
            "#Schema",
            "-H",
            "-O",
            "-A",
            "-E",
            "-o",
            "out.json",
            "-p",
            "cuenv",
            "--tests",
            "--tools",
            "./projects/rawkode.academy",
            "data.yaml",
        ])
        .unwrap();
        assert!(cli_full.all_errors);
        let Command::Eval(a) = cli_full.command else {
            panic!("expected eval");
        };
        assert_eq!(a.expressions, vec!["a", "b.c"]);
        assert_eq!(a.inject, vec!["env=prod", "debug"]);
        assert!(a.inject_vars);
        assert_eq!(a.output_format(), ExportFormat::Json);
        assert!(a.all);
        assert!(a.is_concrete());
        assert_eq!(a.schemas, vec!["#Schema"]);
        assert!(a.show_hidden);
        assert!(a.show_optional);
        assert!(a.show_attributes);
        assert_eq!(a.outfile, Some(PathBuf::from("out.json")));
        assert_eq!(a.package.as_deref(), Some("cuenv"));
        assert!(a.tests);
        assert!(a.tools);
        assert_eq!(a.inputs, vec!["./projects/rawkode.academy", "data.yaml"]);
    }

    #[test]
    fn parse_export_flags() {
        let cli = Cli::try_parse_from(["rscue", "export"]).unwrap();
        let Command::Export(args) = cli.command else {
            panic!("expected export");
        };
        assert_eq!(args.output_format(), ExportFormat::Json);
        assert!(!args.escape_html());
        assert!(!args.compact);

        let cli2 = Cli::try_parse_from([
            "rscue",
            "-E",
            "export",
            "--out",
            "yaml",
            "--escape",
            "--compact",
            "-e",
            "config",
            "-t",
            "k=v",
            "-T",
            "-o",
            "-",
            "-p",
            "app",
            "./...",
        ])
        .unwrap();
        assert!(cli2.all_errors);
        let Command::Export(e) = cli2.command else {
            panic!("expected export");
        };
        assert_eq!(e.output_format(), ExportFormat::Yaml);
        assert!(e.escape_html());
        assert!(e.compact);
        assert_eq!(e.expressions, vec!["config"]);
        assert_eq!(e.inject, vec!["k=v"]);
        assert!(e.inject_vars);
        assert_eq!(e.outfile, Some(PathBuf::from("-")));
        assert_eq!(e.package.as_deref(), Some("app"));
        assert_eq!(e.inputs, vec!["./..."]);
    }

    #[test]
    fn parse_vet_concrete_tristate_and_schema() {
        let cli_default = Cli::try_parse_from(["rscue", "vet", "a.cue"]).unwrap();
        let Command::Vet(v0) = cli_default.command else {
            panic!("expected vet");
        };
        assert_eq!(v0.concrete, None);
        assert_eq!(v0.inputs, vec!["a.cue"]);

        let cli_true = Cli::try_parse_from(["rscue", "vet", "-c", "a.cue"]).unwrap();
        let Command::Vet(v1) = cli_true.command else {
            panic!("expected vet");
        };
        assert_eq!(v1.concrete, Some(true));
        assert_eq!(v1.inputs, vec!["a.cue"]);

        let cli_false = Cli::try_parse_from([
            "rscue",
            "vet",
            "-c=false",
            "-d",
            "#User",
            "-d",
            "#Base",
            "-E",
            "schema.cue",
            "data.json",
        ])
        .unwrap();
        assert!(cli_false.all_errors);
        let Command::Vet(v2) = cli_false.command else {
            panic!("expected vet");
        };
        assert_eq!(v2.concrete, Some(false));
        assert_eq!(v2.schemas, vec!["#User", "#Base"]);
        assert_eq!(v2.inputs, vec!["schema.cue", "data.json"]);
    }

    #[test]
    fn parse_version_and_chdir() {
        let cli = Cli::try_parse_from(["rscue", "-C", "/tmp", "version"]).unwrap();
        assert_eq!(cli.chdir, Some(PathBuf::from("/tmp")));
        assert!(matches!(cli.command, Command::Version(_)));
    }
}

#[cfg(test)]
mod login_args_tests {
    use super::LoginArgs;

    #[test]
    fn debug_hides_the_token() {
        let args = LoginArgs {
            registry: Some("r.example".into()),
            token: Some("appv1_secret".into()),
        };
        let printed = format!("{args:?}");
        assert!(
            !printed.contains("secret") && printed.contains("r.example"),
            "{printed}"
        );
    }
}
