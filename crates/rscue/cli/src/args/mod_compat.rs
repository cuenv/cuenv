//! Cobra command lookup and pflag syntax for the module command tree.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use rscue_core::rawarg;
use rscue_loader::modedit::ModuleEdit;
use rscue_loader::module::go_quote;

use super::{
    Cli, Command, ModArgs, ModCommand, ModEditArgs, ModGetArgs, ModInitArgs, ModMirrorArgs,
    ModPublishArgs, ModResolveArgs, ModTidyArgs,
};

pub struct ModInvocation {
    pub chdir: Option<PathBuf>,
    pub parsed: Result<Cli, (i32, String)>,
}

pub fn try_parse_mod(args: &[OsString]) -> Option<ModInvocation> {
    let mut args = args
        .iter()
        .skip(1)
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()?;
    let chdir = take_leading_chdir(&mut args).map(|dir| rawarg::path(dir).into_owned());
    let index = command_position(&args)?;
    let parsed = match args.remove(index) {
        "mod" => parse_mod(args),
        "help" => parse_help_topic(&args)?,
        _ => return None,
    };
    Some(ModInvocation { chdir, parsed })
}

fn take_leading_chdir<'a>(args: &mut Vec<&'a str>) -> Option<&'a str> {
    let first = *args.first()?;
    if let Some(dir) = first
        .strip_prefix("-C=")
        .or_else(|| first.strip_prefix("--chdir="))
    {
        args.remove(0);
        Some(dir)
    } else if matches!(first, "-C" | "--chdir") && args.len() > 1 {
        let dir = args[1];
        args.drain(..2);
        Some(dir)
    } else {
        None
    }
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn parse_mod(mut args: Vec<&str>) -> Result<Cli, (i32, String)> {
    let position = command_position(&args);
    let command = position.map_or("", |index| args[index]);
    let local_flags: Option<&[Flag]> = match command {
        "edit" => Some(EDIT_FLAGS),
        "fix" | "get" => Some(&[]),
        "init" => Some(INIT_FLAGS),
        "mirror" => Some(MIRROR_FLAGS),
        "publish" => Some(PUBLISH_FLAGS),
        "resolve" => Some(RESOLVE_FLAGS),
        "tidy" => Some(TIDY_FLAGS),
        _ => None,
    };
    let group = local_flags.is_none();
    if !group {
        args.remove(position.expect("a matched subcommand has a position"));
    }

    let flags = ParsedFlags::parse(
        &args,
        local_flags.unwrap_or_default(),
        if group { Group::Yes } else { Group::No },
    )
    .map_err(|message| (1, format!("{message}\n")))?;
    if flags.enabled("help") {
        return Err((0, help(command)));
    }
    if command == "get" && flags.positional.is_empty() {
        return Err((1, "requires at least 1 arg(s), only received 0\n".into()));
    }
    let exact_args = match command {
        "edit" | "fix" => Some(0),
        "publish" => Some(1),
        _ => None,
    };
    if let Some(count) = exact_args
        && flags.positional.len() != count
    {
        return Err((
            1,
            format!(
                "accepts {count} arg(s), received {}\n",
                flags.positional.len()
            ),
        ));
    }

    let all_errors = flags.enabled("all-errors");
    let positional = flags
        .positional
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
    let command = match command {
        "edit" => ModCommand::Edit(ModEditArgs { edits: flags.edits }),
        "fix" => ModCommand::Fix,
        "get" => ModCommand::Get(ModGetArgs { args: positional }),
        "init" => ModCommand::Init(ModInitArgs {
            args: positional,
            force: flags.enabled("force"),
            source: flags.values.get("source").copied().unwrap_or("").to_owned(),
            language_version: flags
                .values
                .get("language-version")
                .copied()
                .unwrap_or("current")
                .to_owned(),
        }),
        "mirror" => ModCommand::Mirror(ModMirrorArgs {
            modules: positional,
            all_versions: flags.enabled("all-versions"),
            dry_run: flags.enabled("dry-run"),
            from: flags.values.get("from").map(|value| (*value).to_owned()),
            to: flags.values.get("to").map(|value| (*value).to_owned()),
            use_mod: flags.enabled("mod"),
            no_deps: flags.enabled("no-deps"),
        }),
        "publish" => ModCommand::Publish(ModPublishArgs {
            version: flags.positional[0].to_owned(),
            dry_run: flags.enabled("dry-run"),
            json: flags.enabled("json"),
            out: flags.values.get("out").map(|value| (*value).to_owned()),
        }),
        "resolve" => ModCommand::Resolve(ModResolveArgs {
            args: positional,
            deps: flags.enabled("deps"),
        }),
        "tidy" => ModCommand::Tidy(ModTidyArgs {
            args: positional,
            check: flags.values.get("check").map(|value| (*value).to_owned()),
            local_only: flags
                .values
                .get("local-only")
                .map(|value| (*value).to_owned()),
        }),
        _ => {
            let mut message = "mod must be run as one of its subcommands".to_owned();
            if let Some(arg) = positional.first() {
                message.push_str(": unknown subcommand ");
                message.push_str(&go_quote(arg, '"'));
            }
            message.push_str("\nRun 'cue help mod' for known subcommands.\n");
            return Err((1, message));
        }
    };
    Ok(Cli {
        all_errors,
        chdir: None,
        command: Command::Mod(ModArgs { command }),
    })
}

/// Subcommands whose help text is ported; `help mod registry|rename|upgrade` is left to clap.
const HELP_COMMANDS: [&str; 8] = [
    "edit", "fix", "get", "init", "mirror", "publish", "resolve", "tidy",
];

/// `cue help mod [command]`: Cobra's help command, which prints a command's help without
/// the `-h` flag line, and reports an unknown topic with the nearest command's usage.
#[expect(
    clippy::unwrap_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
#[expect(
    clippy::match_same_arms,
    reason = "kept for readability or API shape; see the lint's documentation"
)]
fn parse_help_topic(args: &[&str]) -> Option<Result<Cli, (i32, String)>> {
    if !args.contains(&"mod") {
        return None;
    }
    let flags = match ParsedFlags::parse(args, &[], Group::No) {
        Ok(flags) => flags,
        Err(message) => return Some(Err((1, format!("{message}\n")))),
    };
    let ["mod", topic @ ..] = flags.positional.as_slice() else {
        return None;
    };
    if flags.enabled("help") {
        return Some(Err((0, HELP_HELP.to_owned())));
    }
    let command = match topic.first() {
        None => "",
        Some(command) if HELP_COMMANDS.contains(command) => command,
        Some(&("registry" | "rename" | "upgrade")) => return None,
        Some(_) => "",
    };
    let help = without_help_flag(&help(command));
    if topic.len() == usize::from(!command.is_empty()) {
        return Some(Err((0, help)));
    }
    let (_, usage) = help.split_once("\nUsage:").unwrap();
    let topic = flags.positional.join(" ");
    Some(Err((
        1,
        format!("Unknown help topic: {topic}\nUsage:{usage}"),
    )))
}

const HELP_HELP: &str = r"show help text for a command or topic

Usage:
  cue help [command] [flags]

Flags:
  -h, --help[=true|false]   help for help

Global Flags:
  -E, --all-errors[=true|false]   print all available errors
  -C, --chdir string              change working directory before running command (must be the first flag)
  -i, --ignore[=true|false]       proceed in the presence of errors

Additional help topics:
  cue help commands       user-defined commands
  cue help embed          file embedding
  cue help environment    environment variables
  cue help experiments    experimental language features
  cue help filetypes      supported file types and qualifiers
  cue help flags          common flags for composing packages
  cue help injection      inject files or values into specific fields for a build
  cue help inputs         package list, patterns, and files
  cue help modules        module support
  cue help registryconfig module registry configuration
";

/// Cobra's help command omits the `-h` flag line, and a `Flags:` section it leaves empty.
fn without_help_flag(help: &str) -> String {
    let mut lines: Vec<&str> = help
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("  -h, --help[=true|false]"))
        .collect();
    if let Some(flags) = lines.iter().position(|line| *line == "Flags:\n")
        && lines.get(flags + 1).is_none_or(|line| *line == "\n")
    {
        lines.drain(flags.saturating_sub(1)..=flags);
    }
    lines.concat()
}

/// Cobra skips potential flag values while locating a subcommand, even for unknown flags.
fn command_position(args: &[&str]) -> Option<usize> {
    let mut args = args.iter().enumerate();
    while let Some((index, arg)) = args.next() {
        if *arg == "--" {
            break;
        }
        if let Some(name) = arg.strip_prefix("--") {
            if !name.contains('=')
                && !GLOBAL_FLAGS
                    .iter()
                    .any(|flag| flag.name == name && flag.boolean)
            {
                args.next();
            }
        } else if let Some(short) = arg.strip_prefix('-') {
            if short.len() == 1
                && !GLOBAL_FLAGS
                    .iter()
                    .any(|flag| flag.short == short.chars().next() && flag.boolean)
            {
                args.next();
            }
        } else if !arg.is_empty() {
            return Some(index);
        }
    }
    None
}

type EditParser = fn(&str) -> Result<ModuleEdit, String>;

struct Flag {
    name: &'static str,
    short: Option<char>,
    boolean: bool,
    edit: Option<EditParser>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boolean {
    Yes,
    No,
}

impl Flag {
    const fn new(name: &'static str, short: Option<char>, boolean: Boolean) -> Self {
        let boolean = matches!(boolean, Boolean::Yes);
        Self {
            name,
            short,
            boolean,
            edit: None,
        }
    }

    const fn editing(name: &'static str, boolean: Boolean, edit: EditParser) -> Self {
        let boolean = matches!(boolean, Boolean::Yes);
        Self {
            name,
            short: None,
            boolean,
            edit: Some(edit),
        }
    }

    fn display_name(&self) -> String {
        match self.short {
            Some(short) => format!("-{short}, --{}", self.name),
            None => format!("--{}", self.name),
        }
    }
}

const GLOBAL_FLAGS: &[Flag] = &[
    Flag::new("all-errors", Some('E'), Boolean::Yes),
    Flag::new("chdir", Some('C'), Boolean::No),
    Flag::new("help", Some('h'), Boolean::Yes),
    Flag::new("ignore", Some('i'), Boolean::Yes),
];
const EDIT_FLAGS: &[Flag] = &[
    Flag::editing("drop-replace", Boolean::No, ModuleEdit::drop_replace),
    Flag::editing("drop-require", Boolean::No, ModuleEdit::drop_require),
    Flag::editing("drop-source", Boolean::Yes, drop_source),
    Flag::editing(
        "language-version",
        Boolean::No,
        ModuleEdit::language_version,
    ),
    Flag::editing("module", Boolean::No, ModuleEdit::module),
    Flag::editing("replace", Boolean::No, ModuleEdit::replace),
    Flag::editing("require", Boolean::No, ModuleEdit::require),
    Flag::editing("source", Boolean::No, ModuleEdit::source),
];
const INIT_FLAGS: &[Flag] = &[
    Flag::new("force", Some('f'), Boolean::Yes),
    Flag::new("language-version", None, Boolean::No),
    Flag::new("source", None, Boolean::No),
];
const MIRROR_FLAGS: &[Flag] = &[
    Flag::new("all-versions", Some('a'), Boolean::Yes),
    Flag::new("dry-run", Some('n'), Boolean::Yes),
    Flag::new("from", None, Boolean::No),
    Flag::new("mod", Some('m'), Boolean::Yes),
    Flag::new("no-deps", None, Boolean::Yes),
    Flag::new("to", None, Boolean::No),
];
const PUBLISH_FLAGS: &[Flag] = &[
    Flag::new("dry-run", Some('n'), Boolean::Yes),
    Flag::new("json", None, Boolean::Yes),
    Flag::new("out", None, Boolean::No),
];
const RESOLVE_FLAGS: &[Flag] = &[Flag::new("deps", None, Boolean::Yes)];
const TIDY_FLAGS: &[Flag] = &[
    Flag::new("check", None, Boolean::Yes),
    Flag::new("local-only", None, Boolean::Yes),
];

#[derive(Default)]
struct ParsedFlags<'a> {
    values: BTreeMap<&'static str, &'a str>,
    positional: Vec<&'a str>,
    edits: Vec<ModuleEdit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Yes,
    No,
}

impl<'a> ParsedFlags<'a> {
    fn parse(mut args: &[&'a str], local_flags: &[Flag], group: Group) -> Result<Self, String> {
        let group = matches!(group, Group::Yes);
        let lookup = || GLOBAL_FLAGS.iter().chain(local_flags);
        let mut parsed = Self::default();
        while let Some((&arg, rest)) = args.split_first() {
            args = rest;
            if arg == "--" {
                parsed.positional.extend_from_slice(args);
                break;
            }
            if let Some(long) = arg.strip_prefix("--") {
                if long.starts_with(['-', '=']) {
                    return Err(format!("bad flag syntax: {arg}"));
                }
                let (name, attached) = match long.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (long, None),
                };
                let Some(flag) = lookup().find(|flag| flag.name == name) else {
                    if !group {
                        return Err(format!("unknown flag: --{name}"));
                    }
                    if attached.is_none() {
                        args = skip_unknown_value(args);
                    }
                    continue;
                };
                let value = match (attached, flag.boolean) {
                    (Some(value), _) => value,
                    (None, true) => "true",
                    (None, false) => args
                        .split_first()
                        .map(|(&value, rest)| {
                            args = rest;
                            value
                        })
                        .ok_or_else(|| format!("flag needs an argument: --{name}"))?,
                };
                parsed.set(flag, value)?;
            } else if let Some(mut shorts) = arg.strip_prefix('-').filter(|s| !s.is_empty()) {
                let following = args;
                while let Some(short) = shorts.chars().next() {
                    args = following;
                    let rest = &shorts[short.len_utf8()..];
                    let attached = rest.strip_prefix('=').filter(|s| !s.is_empty());
                    let Some(flag) = lookup().find(|flag| flag.short == Some(short)) else {
                        if !group {
                            // pflag interprets the byte as a rune, then quotes the first
                            // byte of that rune's UTF-8 representation.
                            let byte = rawarg::take_escaped_byte(shorts)
                                .map_or(shorts.as_bytes()[0], |(byte, _)| 0xc0 | (byte >> 6));
                            let shorthand = char::from(byte).to_string();
                            return Err(format!(
                                "unknown shorthand flag: {} in -{shorts}",
                                go_quote(&shorthand, '\'')
                            ));
                        }
                        if attached.is_some() {
                            break;
                        }
                        args = skip_unknown_value(args);
                        shorts = rest;
                        continue;
                    };
                    if let Some(value) = attached {
                        parsed.set(flag, value)?;
                        break;
                    }
                    if flag.boolean {
                        parsed.set(flag, "true")?;
                        shorts = rest;
                        continue;
                    }
                    let value = if rest.is_empty() {
                        let Some((&value, remaining)) = args.split_first() else {
                            return Err(format!(
                                "flag needs an argument: {} in -{shorts}",
                                go_quote(&short.to_string(), '\'')
                            ));
                        };
                        args = remaining;
                        value
                    } else {
                        rest
                    };
                    parsed.set(flag, value)?;
                    break;
                }
            } else {
                parsed.positional.push(arg);
            }
        }
        Ok(parsed)
    }

    fn enabled(&self, name: &str) -> bool {
        self.values.get(name) == Some(&"true")
    }

    fn set(&mut self, flag: &Flag, value: &'a str) -> Result<(), String> {
        let invalid = |reason: &str| {
            let name = flag.display_name();
            format!(
                "invalid argument {} for {} flag: {reason}",
                go_quote(value, '"'),
                go_quote(&name, '"')
            )
        };
        let value = if flag.name == "chdir" {
            return Err(invalid("must be the first argument"));
        } else if let Some(edit) = flag.edit {
            self.edits
                .push(edit(value).map_err(|reason| invalid(&reason))?);
            return Ok(());
        } else if flag.boolean {
            if pflag_bool(value).map_err(invalid)? {
                "true"
            } else {
                "false"
            }
        } else {
            value
        };
        self.values.insert(flag.name, value);
        Ok(())
    }
}

fn drop_source(value: &str) -> Result<ModuleEdit, String> {
    match pflag_bool(value) {
        Ok(true) => Ok(ModuleEdit::drop_source()),
        Ok(false) => Err("cannot set --drop-source to false".into()),
        Err(_) => Err(format!(
            "strconv.ParseBool: parsing {}: invalid syntax",
            go_quote(value, '"')
        )),
    }
}

pub fn pflag_bool(value: &str) -> Result<bool, &'static str> {
    match value {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => Err("must be true or false"),
    }
}

fn skip_unknown_value<'a, 'b>(args: &'a [&'b str]) -> &'a [&'b str] {
    match args.split_first() {
        Some((first, rest)) if !first.starts_with('-') => rest,
        _ => args,
    }
}

// Help text from CUE v0.18.0's cmd/cue/cmd/mod*.go and Cobra's usage template.
fn help(command: &str) -> String {
    const GLOBAL_HELP: &str = "
Global Flags:
  -E, --all-errors[=true|false]   print all available errors
  -C, --chdir string              change working directory before running command (must be the first flag)
  -i, --ignore[=true|false]       proceed in the presence of errors
";

    let (body, footer) = match command {
        "edit" => (
            r"Edit provides a command-line interface for editing cue.mod/module.cue.
It reads only that file; it does not look up information about the modules
involved.

The editing flags specify a sequence of editing operations.

The --require=path@version and --drop-require=path@majorversion flags add
and drop a requirement on the given module path and version. Note that
--require overrides any existing requirements on path. These flags are
mainly for tools that understand the module graph. Users should prefer
'cue mod get path@version' which makes other cue.mod adjustments as
needed to satisfy constraints imposed by other modules.

The --replace=path@majorversion=replacement and
--drop-replace=path@majorversion flags add and drop a module replace for
the given module path. A replacement is either a local directory or a module
path with version (e.g. example.com/bar@v0.1.0). Because module replaces
are not permitted in published modules, these edits are applied to
cue.mod/local-module.cue rather than cue.mod/module.cue.

The --module flag changes the module's path (the module.cue file's module field).
The --source flag changes the module's declared source.
The --drop-source flag removes the source field.

Usage:
  cue mod edit [flags]

Flags:
      --drop-replace string        remove a module replace from local-module.cue
      --drop-require string        remove a requirement
      --drop-source[=true|false]   remove the source field
  -h, --help[=true|false]          help for edit
      --language-version string    set language.version ('current' means current language version)
      --module string              set the module path
      --replace string             add a module replace (path@majorversion=replacement) to local-module.cue
      --require string             add a required module@version
      --source string              set the source field
",
            "",
        ),
        "fix" => (
            r"Fix provides a way to migrate from a legacy module.cue file
to the new standard syntax. It

- adds a language.version field
- moves unrecognized fields into the custom.legacy field
- adds a major version to the module path

If there is no module path, it chooses an arbitrary path (test.example@v0).

If the module.cue file is already compatible with the new syntax,
it is just formatted without making any other changes.

Usage:
  cue mod fix [flags]

Flags:
  -h, --help[=true|false]   help for fix
",
            "",
        ),
        "get" => (
            r#"Get updates module dependencies, fetching new dependencies if
needed and changing versions to specified versions. It can downgrade
a version only when a higher version is not required by other
dependencies.

Each argument specifies a module path and optionally a version
suffix. If there is no version suffix, the latest non-prerelease version
of the module will be requested; alternatively a suffix of "@latest"
also specifies the latest version.

A version suffix can contain a major version only (@v1), a major and minor
version (@v1.2) or full version (@v1.2.3). If minor or patch version is omitted, the
latest non-prerelease version will be chosen that has the same major
and minor versions.

If the desired version cannot be chosen (for example because a
dependency already uses a later version than the desired version),
this command will fail.

See "cue help environment" for details on how $CUE_REGISTRY is used to
determine the modules registry.

Usage:
  cue mod get [flags]

Flags:
  -h, --help[=true|false]   help for get
"#,
            "",
        ),
        "init" => (
            r#"Init initializes a cue.mod directory in the current directory, in effect
creating a new module rooted at the current directory. The cue.mod
directory must not already exist.

If the module name is not provided, a default module path (cue.example) will be
used.

Usage:
  cue mod init [module] [flags]

Flags:
  -f, --force[=true|false]        force moving old-style cue.mod file
  -h, --help[=true|false]         help for init
      --language-version string   set the language version ('current' means current language version) (default "current")
      --source string             set the source field
"#,
            "",
        ),
        "mirror" => (
            r#"This commmand ensures that a set of modules and their dependencies
are available ("mirrored") in a registry.

For each module specified on the command line, it ensures that the module and
all the modules it depends on are present in both the "from" registry and the
"to" registry, and that the contents are the same in each. If --no-deps is
specified then the module will be mirrored without its dependencies.

A module may be specified as <module>@<version>, in which case the
specified version will be mirrored. If the version is canonical (for example v1.2.3), then
exactly that version will be mirrored, otherwise (for example v1) the latest
corresponding version will be mirrored (or all corresponding versions if --all-versions
is specified).

For example:

	# Copy from $CUE_REGISTRY (usually the Central Registry) to my.registry.example
	cue mod mirror --to my.registry.example foo.com/m1@v1.2.3 bar.org@v2

will copy the exact module foo.com/m1@v1.2.3 but the latest version
of bar.org@2, or all v2.x.y versions if --all-versions is given.
If no major version is specified, the latest major version will be chosen.

By default the latest version is chosen by consulting the source registry,
unless the --mod flag is specified, in which case the current module's
dependencies will be used. When --mod is given and no modules
are specified on the command line, all the current module's dependencies will
be mirrored.

Usage:
  cue mod mirror [module...] [flags]

Flags:
  -a, --all-versions[=true|false]   copy all available versions of the specified modules
  -n, --dry-run[=true|false]        only run simulation
      --from string                 source registry (defaults to $CUE_REGISTRY)
  -h, --help[=true|false]           help for mirror
  -m, --mod[=true|false]            mirror the current main module's dependency modules by default
      --no-deps[=true|false]        do not copy module dependencies
      --to string                   destination registry (defaults to $CUE_REGISTRY)
"#,
            "",
        ),
        "publish" => (
            r#"Publish the current module to an OCI registry. It consults
$CUE_REGISTRY to determine where the module should be published (see
"cue help environment" for details). Also note that this command does
no dependency or other checks at the moment.

When the --dry-run flag is specified, nothing will actually be written
to a registry, but all other checks will take place.

The --json flag can be used to find out more information about the upload.

The --out flag can be used to write the module's contents to a directory
in OCI Image Layout format. See this link for more details on the format:
https://github.com/opencontainers/image-spec/blob/8f3820ccf8f65db8744e626df17fe8a64462aece/image-layout.md

Usage:
  cue mod publish <version> [flags]

Flags:
  -n, --dry-run[=true|false]   only run simulation
  -h, --help[=true|false]      help for publish
      --json[=true|false]      print verbose information in JSON format (implies --dry-run)
      --out string             write module contents to specified directory in OCI Image Layout format (implies --dry-run)
"#,
            "",
        ),
        "resolve" => (
            r#"This command prints information about how a given
module path will resolve to an actual registry in the
form of an OCI reference.

If the module version (which must be a canonical semver version)
is omitted, it omits the tag from the reference.

It only consults local information - it works lexically
with respect to the registry configuration (see "cue help registryconfig")
and does not make any network calls to check whether
the module exists.

If no arguments are provided, the current module path is used.
This is equivalent to specifying "." as an argument, which
also refers to the current module.

If the --deps flag is provided, all dependencies from the current
module are resolved and displayed. The --deps flag cannot be used
with module path arguments.

Usage:
  cue mod resolve [<modulepath>[@<version>] ...] [flags]

Flags:
      --deps[=true|false]   resolve all dependencies in the current module
  -h, --help[=true|false]   help for resolve
"#,
            "",
        ),
        "tidy" => (
            r#"Tidy resolves all module dependencies in the current module and updates
the cue.mod/module.cue file to reflect them.

It also removes dependencies that are not needed.

It will attempt to fetch modules that aren't yet present in the
dependencies by fetching the latest available version from
a registry.

See "cue help environment" for details on how $CUE_REGISTRY is used to
determine the modules registry.

Usage:
  cue mod tidy [flags]

Flags:
      --check[=true|false]        check for tidiness after fetching dependencies; fail if module.cue would be updated
  -h, --help[=true|false]         help for tidy
      --local-only[=true|false]   only update cue.mod/local-module.cue, leaving cue.mod/module.cue unchanged
"#,
            "",
        ),
        _ => (
            r"Mod groups commands which operate on CUE modules.

Note that support for modules is built into all the cue commands, not
just 'cue mod'.

See also:
	cue help modules

Usage:
  cue mod <cmd> [arguments] [flags]
  cue mod [command]

Available Commands:
  edit        edit cue.mod/module.cue
  fix         fix a legacy cue.mod/module.cue file
  get         add and upgrade module dependencies
  init        initialize new module in current directory
  mirror      mirror module content between registries
  publish     publish the current module to a registry
  registry    start a local in-memory module registry
  rename      rename the current module
  resolve     Show how a module path resolves to a registry
  tidy        download and tidy module dependencies
  upgrade     upgrade the module to a new language version

Flags:
  -h, --help[=true|false]   help for mod
",
            "\nUse \"cue mod [command] --help\" for more information about a command.\n",
        ),
    };
    format!("{body}{GLOBAL_HELP}{footer}")
}
