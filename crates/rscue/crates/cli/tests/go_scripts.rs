//! Runs Go `cue`'s own testscript files for `mod get`, `mod init`, `mod resolve`, `mod tidy`
//! and registry publishing and auth
//! (`tests/testdata/go_scripts`) against `rscue`.
//!
//! Supports the testscript commands used by the fixtures, including `cp`, `chmod`, and
//! `[windows] skip`. Each `_registry<id>` directory is served by a [`MockRegistry`], with
//! `CUE_REGISTRY<id>` pointing at it, as Go's `cuetestscript.Setup` does.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use clap::CommandFactory;
use regex::Regex;
use rscue_loader::testing::{MockRegistry, TokenCredential};

const LANGUAGE_VERSION: &str = "v0.18.0";
const EVAL_FIELD_ALIGNMENT: &str =
    "eval uses one space after each colon, while Go aligns values across fields";

/// Script steps that check loader and eval/export parity gaps or later mod commands.
/// `(script, line, reason)`. Each must still fail, so a fixed gap is noticed and removed.
const KNOWN_GAPS: &[(&str, usize, &str)] = &[
    (
        "inside_cuemod",
        11,
        "loader: reports a cue.mod directory error for an argument Go treats as an unknown file type",
    ),
    (
        "inside_cuemod",
        13,
        "loader: rejects explicitly named cue.mod/module.cue outside cue.mod",
    ),
    (
        "inside_cuemod",
        14,
        "loader: rejects explicitly named cue.mod/module.cue outside cue.mod",
    ),
    (
        "modload_unreadable_file",
        13,
        "loader: unreadable dependency errors lack import context",
    ),
    ("mod_absolute_package", 18, "cue cmd is not implemented"),
    ("mod_absolute_package", 19, "cue cmd is not implemented"),
    ("mod_absolute_package", 21, "cue cmd is not implemented"),
    ("mod_absolute_package", 22, "cue cmd is not implemented"),
    ("mod_absolute_package", 25, "cue cmd is not implemented"),
    (
        "mod_absolute_package",
        29,
        "vet -d renders conflicts against the synthetic eval expression instead of Go's source positions",
    ),
    ("modpublish_badpath", 12, "mod publish is unavailable, so it cannot report the invalid module path"),
    ("modpublish_gitignored", 15, "mod publish is unavailable, so it cannot report that git ignores the module file"),
    ("modpublish_no_vcs_directory", 6, "mod publish is unavailable, so it never checks for a git repository"),
    (
        "modtidy_with_build_attrs",
        20,
        "eval prints single-field structs with braces, not Go's `x: self: ...`",
    ),
    (
        "modtidy_with_build_attrs",
        22,
        "eval prints single-field structs with braces, not Go's `x: self: ...`",
    ),
    (
        "modtidy_with_build_attrs",
        23,
        "eval accepts an injected tag that no file uses; Go rejects it",
    ),
    (
        "modtidy_with_build_attrs",
        24,
        "eval accepts an injected tag that no file uses; Go rejects it",
    ),
    (
        "modtidy_with_generated_code",
        11,
        "export orders an embedded package's fields after local fields",
    ),
    (
        "pkg_resolution_multiple_packages_no_matching_path_element",
        11,
        "the relative directory's multiple-package diagnostic uses L006 and an absolute path",
    ),
    (
        "pkg_resolution_multiple_packages_no_matching_path_element",
        14,
        "the relative directory's multiple-package diagnostic uses L006 and an absolute path",
    ),
    ("registry_mux", 4, EVAL_FIELD_ALIGNMENT),
    ("registry_mux", 9, EVAL_FIELD_ALIGNMENT),
    ("registry_mux", 15, EVAL_FIELD_ALIGNMENT),
    ("registry_mux", 20, EVAL_FIELD_ALIGNMENT),
    ("registry_mux_auth", 8, EVAL_FIELD_ALIGNMENT),
    ("registry_nocache", 53, "mod publish is a later slice"),
    ("registry_publish_auth", 10, "mod publish is unavailable, so it cannot push to the basic-auth registry"),
    ("registry_publish_auth", 11, "the unavailable mod publish command prints no publish status"),
    ("registry_publish_auth", 13, "the authenticated registry has no published module to evaluate"),
    ("registry_publish_auth", 14, "evaluation produces no output without the published module"),
    ("registry_publish_json", 9, "mod publish is unavailable, so it cannot report an archive's file list and reference"),
    ("registry_publish_json", 15, "the unavailable mod publish command supplies no JSON to validate"),
    ("registry_publish_non_root", 8, "mod publish is unavailable, so it cannot push to a repository prefix"),
    ("registry_publish_non_root", 9, "the unavailable mod publish command prints no prefixed reference"),
    ("registry_publish_to_image", 7, "mod publish is unavailable, so it cannot write an OCI image layout"),
    ("registry_publish_to_image", 8, "the unavailable mod publish command prints no image path"),
    ("registry_publish_to_image", 10, "the unavailable mod publish command creates no oci-layout file"),
    ("registry_publish_to_image", 11, "the unavailable mod publish command creates no image index"),
    ("registry_publish_to_image", 12, "the unavailable mod publish command creates no blob directory"),
    ("registry_ratelimit", 13, "mod publish is a later slice"),
    ("registry_simple", 2, EVAL_FIELD_ALIGNMENT),
    ("registry_simple", 7, "the trim command is unavailable"),
    ("registry_simple", 9, "the fmt command is unavailable"),
    (
        "registry_unauthorized",
        13,
        "mod publish is unavailable, so stderr lacks the registry host and 401 from pushing the module",
    ),
];

#[test]
fn go_mod_scripts() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/testdata/go_scripts");
    let mut scripts: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "txtar"))
        .collect();
    scripts.sort();
    assert!(
        !scripts.is_empty(),
        "expected the Go scripts in {}",
        dir.display()
    );

    let failures: Vec<String> = scripts
        .iter()
        .filter_map(|path| {
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            Script::run(&name, &std::fs::read_to_string(path).unwrap())
                .err()
                .map(|err| format!("{name}: {err}"))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {} scripts failed:\n\n{}",
        failures.len(),
        scripts.len(),
        failures.join("\n\n")
    );
}

/// Splits a txtar archive into its comment (the script) and its files.
fn parse_txtar(text: &str) -> (String, Vec<(String, String)>) {
    let mut script = String::new();
    let mut files: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        let header = line
            .trim_end_matches('\n')
            .strip_prefix("-- ")
            .and_then(|rest| rest.strip_suffix(" --"));
        match (header, files.last_mut()) {
            (Some(name), _) => files.push((name.trim().to_owned(), String::new())),
            (None, Some((_, data))) => data.push_str(line),
            (None, None) => script.push_str(line),
        }
    }
    (script, files)
}

struct Script {
    _root: tempfile::TempDir,
    work: PathBuf,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
    stdout: String,
    stderr: String,
    registries: Vec<MockRegistry>,
}

impl Script {
    fn run(name: &str, text: &str) -> Result<(), String> {
        let (commands, files) = parse_txtar(text);
        let mut script = Self::setup(&files);
        for (index, line) in commands.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let number = index + 1;
            if line.starts_with("[windows] skip ") {
                if cfg!(windows) {
                    return Ok(());
                }
                continue;
            }
            if line.starts_with("[!exec:git] skip ") {
                if Command::new("git").arg("--version").output().is_err() {
                    return Ok(());
                }
                continue;
            }
            // These standalone smoke checks cover commands outside the module CLI scope.
            if name == "registry_nocache"
                && let Some(command @ ("fmt" | "def")) = line.strip_prefix("exec cue ")
                    .and_then(|args| args.split_whitespace().next())
                && rscue_cli::args::Cli::command().find_subcommand(command).is_none()
            {
                eprintln!("{name}:{number}: skipped unsupported `{line}`");
                continue;
            }
            let result = script.command(line);
            let known_gap = KNOWN_GAPS
                .iter()
                .any(|&(script, gap, _)| script == name && gap == number);
            match (result, known_gap) {
                (Err(err), false) => return Err(format!("line {number}: {line}\n{err}")),
                (Ok(()), true) => {
                    return Err(format!(
                        "line {number}: {line}\nnow passes; remove it from KNOWN_GAPS"
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn setup(files: &[(String, String)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        // Go makes the work directory's parent a module so a lookup never walks further up.
        std::fs::create_dir(root.path().join("cue.mod")).unwrap();
        let work = root.path().join("work");
        for (name, data) in files {
            let path = work.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, data).unwrap();
        }

        let mut env = BTreeMap::from([
            ("WORK".to_owned(), work.display().to_string()),
            (
                "CUE_CACHE_DIR".to_owned(),
                work.join(".tmp/cache").display().to_string(),
            ),
            (
                "CUE_CONFIG_DIR".to_owned(),
                work.join(".tmp/config").display().to_string(),
            ),
            (
                "CUE_LANGUAGE_VERSION".to_owned(),
                LANGUAGE_VERSION.to_owned(),
            ),
            (
                "CUE_LANGUAGE_VERSION_BUGFIX".to_owned(),
                "v0.18.99".to_owned(),
            ),
            ("CUE_REGISTRY".to_owned(), "none".to_owned()),
        ]);
        let mut registries = Vec::new();
        for id in registry_ids(&work) {
            let registry = MockRegistry::start();
            let dir = work.join(format!("_registry{id}"));
            let prefix = std::fs::read_to_string(work.join(format!("_registry{id}_prefix")))
                .unwrap_or_default();
            let prefix = prefix.trim();
            push_modules(&registry, &dir, prefix);
            let auth_config = dir.join("auth.json");
            if auth_config.is_file() {
                configure_auth(&registry, &auth_config);
            }
            if work.join(format!("_registry{id}_gzip")).is_file() {
                registry.compress_responses();
            }
            let location = if prefix.is_empty() {
                registry.host()
            } else {
                format!("{}/{prefix}", registry.host())
            };
            env.insert(format!("CUE_REGISTRY{id}"), format!("{location}+insecure"));
            env.insert(format!("DEBUG_REGISTRY{id}_HOST"), registry.host());
            registries.push(registry);
        }
        Self {
            _root: root,
            cwd: work.clone(),
            work,
            env,
            stdout: String::new(),
            stderr: String::new(),
            registries,
        }
    }

    fn command(&mut self, line: &str) -> Result<(), String> {
        let (negated, line) = match line.strip_prefix('!') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, line),
        };
        let words = self.split(line);
        let (name, args) = words.split_first().ok_or("empty command")?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match (name.as_str(), args.as_slice()) {
            ("exec", [program @ ("cue" | "git"), rest @ ..]) => self.exec(program, rest, negated),
            ("cmp", [a, b]) => self.compare(a, b, false, negated),
            ("cmpenv", [a, b]) => self.compare(a, b, true, negated),
            ("env", assignments) => {
                for assignment in assignments {
                    let (key, value) = assignment.split_once('=').ok_or("env needs KEY=VALUE")?;
                    self.env.insert(key.to_owned(), value.to_owned());
                }
                Ok(())
            }
            ("env-fill", paths) => {
                for path in paths {
                    let path = self.path(path);
                    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    std::fs::write(&path, self.expand(&text)).map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            ("env-read", [key, path]) if !negated => {
                let text = std::fs::read_to_string(self.path(path)).map_err(|e| e.to_string())?;
                let value = text.strip_suffix('\n').unwrap_or(&text);
                self.env.insert((*key).to_owned(), value.to_owned());
                Ok(())
            }
            ("memregistry", [options @ .., key]) if !negated => self.memregistry(options, key),
            ("cd", [dir]) => {
                self.cwd = self.path(dir);
                Ok(())
            }
            ("cp", [stream @ ("stdout" | "stderr"), to]) => {
                std::fs::write(self.path(to), self.contents(stream)?)
                    .map_err(|e| format!("cp {stream} {to}: {e}"))
            }
            ("cp", [from, to]) => {
                let source = self.path(from);
                let mut destination = self.path(to);
                if destination.is_dir() {
                    destination.push(source.file_name().ok_or("cp expects a source file name")?);
                }
                std::fs::copy(source, destination)
                    .map(|_| ())
                    .map_err(|e| format!("cp {from} {to}: {e}"))
            }
            #[cfg(unix)]
            ("chmod", [mode, path]) => {
                use std::os::unix::fs::PermissionsExt;

                let permissions = u32::from_str_radix(mode, 8).map_err(|e| e.to_string())?;
                std::fs::set_permissions(
                    self.path(path),
                    std::fs::Permissions::from_mode(permissions),
                )
                .map_err(|e| format!("chmod {mode} {path}: {e}"))
            }
            ("exists", paths) => {
                for path in paths {
                    if self.path(path).exists() == negated {
                        return Err(format!("{path}: exists is {}", !negated));
                    }
                }
                Ok(())
            }
            ("rm", paths) => {
                for path in paths {
                    let path = self.path(path);
                    // Go testscript makes read-only cache entries writable before removing them.
                    rscue_loader::remove_cache_dir(&path)
                        .map_err(|e| format!("rm {}: {e}", path.display()))?;
                }
                Ok(())
            }
            ("mkdir", paths) => {
                for path in paths {
                    std::fs::create_dir_all(self.path(path)).map_err(|e| e.to_string())?;
                }
                Ok(())
            }
            ("stdout" | "stderr" | "grep", [pattern, rest @ ..]) => {
                let output = match (name.as_str(), rest) {
                    ("stdout", []) => self.stdout.clone(),
                    ("stderr", []) => self.stderr.clone(),
                    ("grep", [file]) => self.contents(file)?,
                    _ => return Err(format!("bad {name} arguments")),
                };
                let found = Regex::new(&format!("(?m){pattern}"))
                    .map_err(|e| e.to_string())?
                    .is_match(&output);
                if found == negated {
                    return Err(format!(
                        "{name} match for {pattern:?} is {found}:\n{output}"
                    ));
                }
                Ok(())
            }
            ("find-files", paths) => {
                self.stdout = paths
                    .iter()
                    .flat_map(|path| files_under(&self.path(path)))
                    .map(|file| {
                        let rel = file.strip_prefix(&self.work).unwrap();
                        format!("{}\n", rel.to_string_lossy().replace('\\', "/"))
                    })
                    .collect();
                Ok(())
            }
            _ => Err(format!("unsupported command {name:?}")),
        }
    }

    fn exec(&mut self, program: &str, args: &[&str], negated: bool) -> Result<(), String> {
        let executable = if program == "cue" { env!("CARGO_BIN_EXE_rscue") } else { program };
        let output: Output = Command::new(executable)
            .args(args)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(std::env::vars().filter(|(key, _)| key == "PATH" || key == "SYSTEMROOT"))
            .env("HOME", self.work.join(".tmp/home"))
            .envs(&self.env)
            .output()
            .map_err(|e| e.to_string())?;
        self.stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        self.stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if output.status.success() == negated {
            return Err(format!(
                "exit status {:?}\nstdout:\n{}\nstderr:\n{}",
                output.status.code(),
                self.stdout,
                self.stderr
            ));
        }
        Ok(())
    }

    fn memregistry(&mut self, options: &[&str], key: &str) -> Result<(), String> {
        const USAGE: &str =
            "usage: memregistry [-auth=username:password] [-error=CODE[:message]] env-var";
        if key.starts_with('-') {
            return Err(USAGE.into());
        }
        let mut auth = None;
        let mut failure = None;
        for option in options {
            if let Some(value) = option.strip_prefix("-auth=") {
                auth = Some(value.split_once(':').ok_or(USAGE)?);
            } else if let Some(value) = option.strip_prefix("-error=") {
                let (code, message) = value.split_once(':').unwrap_or((value, ""));
                if code.is_empty() {
                    return Err(USAGE.into());
                }
                failure = Some((code, message));
            } else {
                return Err(USAGE.into());
            }
        }
        let registry = MockRegistry::start();
        if let Some((username, password)) = auth {
            registry.require_basic_auth(username, password);
        }
        if let Some((code, message)) = failure {
            registry.fail_oci_requests(code, message);
        }
        self.env.insert(key.to_owned(), registry.host());
        self.registries.push(registry);
        Ok(())
    }

    fn compare(&self, got: &str, want: &str, expand: bool, negated: bool) -> Result<(), String> {
        let got = self.contents(got)?;
        let mut want = self.contents(want)?;
        if expand {
            want = self.expand(&want);
        }
        if (got == want) == negated {
            return Err(format!("got:\n{got}\nwant:\n{want}"));
        }
        Ok(())
    }

    fn contents(&self, name: &str) -> Result<String, String> {
        match name {
            "stdout" => Ok(self.stdout.clone()),
            "stderr" => Ok(self.stderr.clone()),
            path => std::fs::read_to_string(self.path(path)).map_err(|e| format!("{path}: {e}")),
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.cwd.join(path)
    }

    /// Expands `$VAR` and `${VAR}`; unknown variables expand to nothing, as in testscript.
    fn expand(&self, text: &str) -> String {
        let pattern = Regex::new(r"\$(?:\{(\w+)\}|(\w+))").unwrap();
        pattern
            .replace_all(text, |caps: &regex::Captures| {
                let key = caps.get(1).or(caps.get(2)).unwrap().as_str();
                self.env.get(key).cloned().unwrap_or_default()
            })
            .into_owned()
    }

    /// Splits a command line into words: single quotes group literally (`''` is a quote),
    /// and variables outside quotes are expanded.
    fn split(&self, line: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut word: Option<String> = None;
        let mut rest = line;
        while let Some(c) = rest.chars().next() {
            if c == '\'' {
                let body = &rest[1..];
                let mut quoted = String::new();
                let mut chars = body.char_indices().peekable();
                let mut end = body.len();
                while let Some((i, c)) = chars.next() {
                    if c == '\'' {
                        if chars.peek().is_some_and(|&(_, next)| next == '\'') {
                            quoted.push('\'');
                            chars.next();
                            continue;
                        }
                        end = i + 1;
                        break;
                    }
                    quoted.push(c);
                }
                word.get_or_insert_default().push_str(&quoted);
                rest = &body[end..];
            } else if c.is_whitespace() {
                words.extend(word.take());
                rest = &rest[c.len_utf8()..];
            } else {
                let len = rest
                    .find(|c: char| c == '\'' || c.is_whitespace())
                    .unwrap_or(rest.len());
                word.get_or_insert_default()
                    .push_str(&self.expand(&rest[..len]));
                rest = &rest[len..];
            }
        }
        words.extend(word);
        words
    }
}

/// Configures auth as Go's modregistrytest does for the ported fixtures.
fn configure_auth(registry: &MockRegistry, path: &Path) {
    let data = std::fs::read(path).unwrap();
    let config: serde_json::Value = serde_json::from_slice(&data).unwrap();
    if config["useTokenServer"].as_bool().unwrap_or(false) {
        registry.require_bearer_token("ok-token-for-registrytest");
        registry.require_token_credentials(TokenCredential::RefreshToken(
            "registrytest-refresh".to_owned(),
        ));
    } else if let Some(token) = config["bearerToken"].as_str().filter(|token| !token.is_empty()) {
        registry.require_static_bearer_token(token);
    } else {
        registry.require_basic_auth(
            config["username"].as_str().unwrap_or_default(),
            config["password"].as_str().unwrap_or_default(),
        );
    }
    if let Some(allow) = config["acl"]["allow"].as_array() {
        let allowed =
            regex::RegexSet::new(allow.iter().map(|pattern| pattern.as_str().unwrap())).unwrap();
        registry.restrict_repositories(
            move |repository| allowed.is_match(repository),
            config["always401"].as_bool().unwrap_or(false),
        );
    }
}

/// The `<id>` of each `_registry<id>` directory (the plain `_registry` has an empty id).
fn registry_ids(work: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(work) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_prefix("_registry")?;
            entry.file_type().ok()?.is_dir().then(|| id.to_owned())
        })
        .collect();
    ids.sort();
    ids
}

/// Pushes each `<path with _ for />_<version>` module directory, as Go's `modregistrytest` reads them.
fn push_modules(registry: &MockRegistry, dir: &Path, prefix: &str) {
    let module_line = Regex::new(r#"(?m)^module:\s*"([^"]+)""#).unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let module_dir = entry.unwrap().path();
        if !module_dir.is_dir() {
            continue;
        }
        let files: Vec<(String, Vec<u8>)> = files_under(&module_dir)
            .into_iter()
            .map(|file| {
                let rel = file.strip_prefix(&module_dir).unwrap();
                (
                    rel.to_string_lossy().replace('\\', "/"),
                    std::fs::read(&file).unwrap(),
                )
            })
            .collect();
        let module_file = files
            .iter()
            .find(|(name, _)| name == "cue.mod/module.cue")
            .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
            .unwrap_or_else(|| panic!("no module.cue in {}", module_dir.display()));
        let module = &module_line.captures(&module_file).unwrap()[1];
        let base = module.split_once('@').map_or(module, |(base, _)| base);
        let dir_name = module_dir.file_name().unwrap().to_string_lossy();
        let version = dir_name
            .strip_prefix(&format!("{}_", base.replace('/', "_")))
            .unwrap_or_else(|| panic!("{dir_name} does not match module {module}"));
        let repository = if prefix.is_empty() {
            base.to_owned()
        } else {
            format!("{prefix}/{base}")
        };
        registry.push_module(&repository, version, &files);
    }
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}
