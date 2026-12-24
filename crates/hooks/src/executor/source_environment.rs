//! Source-hook environment capture.

use crate::types::Hook;
use crate::{Error, Result};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;
use tracing::debug;

type EnvironmentDelta = (HashMap<String, String>, Vec<String>);

/// Inputs for capturing the environment produced by a source hook.
#[derive(Clone, Copy)]
pub struct SourceEnvironmentOptions<'source> {
    /// Receives each line the hook command writes to stderr, as it is
    /// written; `None` only captures it.
    pub stderr_lines: Option<&'source super::output::StderrLines>,
    /// Prior variables carried into source evaluation.
    pub prior_env: &'source HashMap<String, String>,
    /// Time limit for each subprocess.
    pub timeout_seconds: u64,
    /// Variables withheld from the hook command and evaluation shells.
    pub withheld_env: &'source BTreeSet<String>,
}

/// Execute a single source hook and return the resulting environment.
///
/// This bypasses hook approval and state persistence, making it suitable for
/// runtime-backed environment materialization where the manifest itself is the
/// source of truth.
///
/// # Errors
///
/// Returns an error if the hook or source evaluation fails, or if the captured
/// environment contains invalid entries.
pub async fn capture_source_environment(
    hook: Hook,
    prior_env: &HashMap<String, String>,
    timeout_seconds: u64,
) -> Result<HashMap<String, String>> {
    capture_source_environment_with_options(
        hook,
        SourceEnvironmentOptions {
            stderr_lines: None,
            prior_env,
            timeout_seconds,
            withheld_env: &BTreeSet::new(),
        },
    )
    .await
}

/// Capture a source hook environment with explicit child environment exclusions.
///
/// # Errors
/// Returns an error if the hook or source evaluation fails, or if the captured
/// environment contains invalid entries.
pub async fn capture_source_environment_with_options(
    hook: Hook,
    options: SourceEnvironmentOptions<'_>,
) -> Result<HashMap<String, String>> {
    if !hook.source.unwrap_or(false) {
        return Err(Error::configuration(
            "capture_source_environment requires a source hook",
        ));
    }

    let hook_result = super::hook_executor::execute_hook_with_timeout(
        hook,
        super::hook_executor::HookCommandOptions {
            timeout_seconds: options.timeout_seconds,
            withheld_env: options.withheld_env,
            stderr_lines: options.stderr_lines.cloned(),
        },
    )
    .await?;
    if !hook_result.success {
        return Err(Error::process(
            hook_result
                .error
                .unwrap_or_else(|| "Source hook failed".to_string()),
        ));
    }
    let (env_delta, removed_keys) =
        evaluate_shell_environment_with_options(&hook_result.stdout, options).await?;

    let mut environment = options.prior_env.clone();
    for (key, value) in env_delta {
        environment.insert(key, value);
    }
    for key in removed_keys {
        environment.remove(&key);
    }
    environment.retain(|name, _| !is_withheld_environment_name(name, options.withheld_env));

    Ok(environment)
}

/// Detect which shell to use for environment evaluation.
pub(super) async fn detect_shell(withheld_env: &BTreeSet<String>) -> String {
    if is_shell_capable("bash", withheld_env).await {
        return "bash".to_string();
    }

    if is_shell_capable("zsh", withheld_env).await {
        return "zsh".to_string();
    }

    "sh".to_string()
}

async fn is_shell_capable(shell: &str, withheld_env: &BTreeSet<String>) -> bool {
    let check_script = "case x in x) true ;& y) true ;; esac";
    let mut command = Command::new(shell);
    command.arg("-c").arg(check_script);
    remove_withheld_environment(&mut command, withheld_env);
    matches!(
        super::output::run_command(command, None, std::time::Duration::from_secs(3)).await,
        Ok(Some(output)) if output.status.success()
    )
}

/// Evaluate shell script and extract resulting environment variables.
#[cfg(test)]
pub async fn evaluate_shell_environment(
    shell_script: &str,
    prior_env: &HashMap<String, String>,
    timeout_seconds: u64,
) -> Result<EnvironmentDelta> {
    evaluate_shell_environment_with_options(
        shell_script,
        SourceEnvironmentOptions {
            stderr_lines: None,
            prior_env,
            timeout_seconds,
            withheld_env: &BTreeSet::new(),
        },
    )
    .await
}

async fn evaluate_shell_environment_with_options(
    shell_script: &str,
    options: SourceEnvironmentOptions<'_>,
) -> Result<EnvironmentDelta> {
    let SourceEnvironmentOptions {
        prior_env,
        timeout_seconds,
        withheld_env,
        ..
    } = options;
    if prior_env.keys().any(|key| !is_valid_environment_name(key)) {
        return Err(Error::configuration(
            "Prior environment contains an invalid variable name",
        ));
    }
    let delimiter = format!("__CUENV_ENV_START_{}__", uuid::Uuid::new_v4().simple());

    debug!(
        "Evaluating shell script to extract environment ({} bytes)",
        shell_script.len()
    );

    let shell = if let Some(bash_path) = nix_bash_from_script(shell_script) {
        debug!("Detected Nix bash in source script");
        bash_path.to_string_lossy().into_owned()
    } else {
        detect_shell(withheld_env).await
    };

    debug!("Selected a shell for source evaluation");

    let env_cmd = find_env_command();
    let shell_context = ShellContext {
        shell: &shell,
        env_cmd: &env_cmd,
        prior_env,
        withheld_env,
        timeout: std::time::Duration::from_secs(timeout_seconds),
    };
    let env_before = capture_baseline_environment(&shell_context).await?;
    let filtered_script = filter_shell_script(shell_script);
    let output = evaluate_filtered_script(&shell_context, &delimiter, &filtered_script).await?;

    if !output.status.success() {
        return Err(Error::configuration("Source shell evaluation failed"));
    }

    let env_output_bytes = environment_output_bytes(&output.stdout, &delimiter)
        .ok_or_else(|| Error::configuration("Source shell did not finish environment capture"))?;
    let (env_delta, removed_keys) =
        parse_environment_delta(env_output_bytes, &env_before, prior_env)?;

    debug!(
        "Evaluated shell script and extracted {} new/changed environment variables ({} removed)",
        env_delta.len(),
        removed_keys.len()
    );
    Ok((env_delta, removed_keys))
}

pub(super) fn find_env_command() -> String {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("env");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "/usr/bin/env".to_string()
}

pub(super) fn nix_bash_from_script(shell_script: &str) -> Option<PathBuf> {
    for line in shell_script.lines() {
        if let Some(path) = line.strip_prefix("BASH='")
            && let Some(end) = path.find('\'')
        {
            let bash_path = PathBuf::from(&path[..end]);
            if bash_path.exists() {
                return Some(bash_path);
            }
        }
    }

    None
}

struct ShellContext<'shell> {
    shell: &'shell str,
    env_cmd: &'shell str,
    prior_env: &'shell HashMap<String, String>,
    withheld_env: &'shell BTreeSet<String>,
    timeout: std::time::Duration,
}

async fn capture_baseline_environment(
    context: &ShellContext<'_>,
) -> Result<HashMap<String, String>> {
    let mut cmd_before = Command::new(context.shell);
    cmd_before.arg("-c");
    cmd_before.arg(format!("{} -0", shell_quote(context.env_cmd)));
    cmd_before.stdout(Stdio::piped());
    cmd_before.stderr(Stdio::piped());
    cmd_before.envs(context.prior_env);
    remove_withheld_environment(&mut cmd_before, context.withheld_env);

    let output_before = super::output::run_command(cmd_before, None, context.timeout)
        .await?
        .ok_or_else(|| Error::configuration("Baseline environment capture timed out"))?;

    if !output_before.status.success() {
        return Err(Error::configuration(
            "Failed to capture baseline environment",
        ));
    }

    Ok(parse_env_output(&output_before.stdout))
}

/// Drop the diagnostic lines a producer printed among its script, and nothing
/// else.
///
/// A line that starts with `✓`, `sh:` or `bash:` is a status message, not
/// shell. The script itself is passed on byte for byte, though: blank lines
/// stay, and so does every line that is part of a quoted value or a
/// here-document, whatever it starts with, because the shell would read
/// those as data.
pub(super) fn filter_shell_script(shell_script: &str) -> String {
    let mut kept = String::with_capacity(shell_script.len());
    let mut quote = Quote::None;
    let mut heredocs: Vec<Heredoc> = Vec::new();
    for line in shell_script.split_inclusive('\n') {
        if let Some(heredoc) = heredocs.first() {
            let text = line.trim_end_matches(['\n', '\r']);
            let text = if heredoc.strip_tabs {
                text.trim_start_matches('\t')
            } else {
                text
            };
            if text == heredoc.delimiter {
                heredocs.remove(0);
            }
            kept.push_str(line);
            continue;
        }
        if quote == Quote::None && is_diagnostic_line(line) {
            continue;
        }
        quote = scan_line(line, quote, &mut heredocs);
        kept.push_str(line);
    }
    kept
}

fn is_diagnostic_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("✓") || trimmed.starts_with("sh:") || trimmed.starts_with("bash:")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Single,
    Double,
}

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
}

/// The quoting state after `line`, and the here-documents it opens.
fn scan_line(line: &str, mut quote: Quote, heredocs: &mut Vec<Heredoc>) -> Quote {
    let characters: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        match quote {
            Quote::Single => {
                if character == '\'' {
                    quote = Quote::None;
                }
            }
            Quote::Double => match character {
                '\\' => index += 1,
                '"' => quote = Quote::None,
                _ => {}
            },
            Quote::None => match character {
                '\\' => index += 1,
                '\'' => quote = Quote::Single,
                '"' => quote = Quote::Double,
                '#' if index == 0 || characters[index - 1].is_whitespace() => break,
                '<' if characters.get(index + 1) == Some(&'<')
                    && characters.get(index + 2) != Some(&'<') =>
                {
                    index = read_heredoc(&characters, index + 2, heredocs);
                    continue;
                }
                _ => {}
            },
        }
        index += 1;
    }
    quote
}

/// Read the delimiter of a here-document whose `<<` ends just before
/// `index`; the index after it.
fn read_heredoc(characters: &[char], mut index: usize, heredocs: &mut Vec<Heredoc>) -> usize {
    let strip_tabs = characters.get(index) == Some(&'-');
    if strip_tabs {
        index += 1;
    }
    while characters
        .get(index)
        .is_some_and(|character| *character == ' ' || *character == '\t')
    {
        index += 1;
    }
    let mut delimiter = String::new();
    let mut quoted: Option<char> = None;
    while let Some(&character) = characters.get(index) {
        match (quoted, character) {
            (None, '\'' | '"') => quoted = Some(character),
            (Some(open), close) if open == close => quoted = None,
            (None, c) if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | ')') => {
                break;
            }
            (_, c) => delimiter.push(c),
        }
        index += 1;
    }
    if !delimiter.is_empty() {
        heredocs.push(Heredoc {
            delimiter,
            strip_tabs,
        });
    }
    index
}

async fn evaluate_filtered_script(
    context: &ShellContext<'_>,
    delimiter: &str,
    filtered_script: &str,
) -> Result<std::process::Output> {
    if filtered_script.contains('\0') {
        return Err(Error::configuration("Source script contains a null byte"));
    }
    let mut cmd = Command::new(context.shell);
    cmd.arg("-c");
    cmd.arg(source_evaluation_command(delimiter, context.env_cmd));
    cmd.envs(context.prior_env);
    remove_withheld_environment(&mut cmd, context.withheld_env);
    super::output::run_command(cmd, Some(filtered_script.as_bytes()), context.timeout)
        .await?
        .ok_or_else(|| Error::configuration("Source shell evaluation timed out"))
}

pub(super) fn source_evaluation_command(delimiter: &str, env_command: &str) -> String {
    // A fresh, non-exported variable avoids passing the script through argv or
    // accidentally changing an inherited environment variable.
    let variable = format!("__cuenv_source_{}", uuid::Uuid::new_v4().simple());
    format!(
        "set -e\nunset {variable}\n{variable}=$(command cat) || exit 1\neval \"${variable}\" 1>&2\nunset {variable}\nprintf '\\0%s\\0' '{delimiter}'\n{} -0",
        shell_quote(env_command)
    )
}

pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(super) fn remove_withheld_environment(cmd: &mut Command, withheld_env: &BTreeSet<String>) {
    for key in withheld_env {
        cmd.env_remove(key);
    }
    cmd.env_remove("CUENV_HOOK_SESSION");
}

pub(super) fn is_withheld_environment_name(name: &str, withheld_env: &BTreeSet<String>) -> bool {
    #[cfg(windows)]
    {
        withheld_env
            .iter()
            .any(|key| key.eq_ignore_ascii_case(name))
    }
    #[cfg(not(windows))]
    {
        withheld_env.contains(name)
    }
}

pub(super) fn environment_output_bytes<'a>(stdout: &'a [u8], delimiter: &str) -> Option<&'a [u8]> {
    let delimiter_bytes = format!("\0{delimiter}\0").into_bytes();
    let mut matches = stdout
        .windows(delimiter_bytes.len())
        .enumerate()
        .filter_map(|(index, window)| (window == delimiter_bytes).then_some(index));
    let first = matches.next()?;
    if first != 0 || matches.next().is_some() {
        return None;
    }
    Some(&stdout[first + delimiter_bytes.len()..])
}

pub(super) fn is_valid_environment_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) fn parse_env_output(bytes: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(bytes)
        .split('\0')
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

pub(super) fn parse_environment_delta(
    env_output_bytes: &[u8],
    env_before: &HashMap<String, String>,
    prior_env: &HashMap<String, String>,
) -> Result<EnvironmentDelta> {
    let env_output = String::from_utf8_lossy(env_output_bytes);
    let mut env_delta = HashMap::new();
    let mut post_env_keys = std::collections::HashSet::new();

    for line in env_output.split('\0') {
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if should_skip_env_key(key) {
                continue;
            }

            if !is_valid_environment_name(key) {
                if env_before.get(key).is_none_or(|before| before != value) {
                    return Err(Error::configuration(
                        "Source shell returned an invalid environment variable name",
                    ));
                }
                continue;
            }

            if !post_env_keys.insert(key.to_string()) {
                return Err(Error::configuration(
                    "Source shell returned a duplicate environment variable",
                ));
            }

            if env_before.get(key).is_none_or(|before| before != value) {
                env_delta.insert(key.to_string(), value.to_string());
            }
        } else {
            return Err(Error::configuration(
                "Source shell returned a malformed environment entry",
            ));
        }
    }

    let removed_keys = prior_env
        .keys()
        .filter(|key| !should_skip_env_key(key) && !post_env_keys.contains(key.as_str()))
        .cloned()
        .collect();

    Ok((env_delta, removed_keys))
}

fn should_skip_env_key(key: &str) -> bool {
    key.starts_with("BASH_FUNC_")
        || key == "PS1"
        || key == "PS2"
        || key == "_"
        || key == "PWD"
        || key == "OLDPWD"
        || key == "SHLVL"
        || key.starts_with("BASH")
}

#[cfg(test)]
mod filter_tests {
    use super::filter_shell_script;

    #[test]
    fn diagnostic_lines_outside_the_script_are_dropped() {
        let script = "✓ loaded\nsh: note\nbash: note\nexport A=1\n";
        assert_eq!(filter_shell_script(script), "export A=1\n");
    }

    #[test]
    fn a_quoted_value_keeps_every_line_byte_for_byte() {
        for script in [
            "export A='one\n\ntwo'\n",
            "export A='one\n   \ntwo'\n",
            "export A='one\nsh: two'\n",
            "export A=\"one\nbash: two\\\"\n✓ three\"\n",
            "export A='one\r\n\r\ntwo'\r\n",
            "export A=1\n\n\nexport B=2\n",
            "export A='no trailing newline'",
        ] {
            assert_eq!(filter_shell_script(script), script, "{script:?}");
        }
    }

    #[test]
    fn a_here_document_keeps_every_line() {
        let script = "cat <<EOF\n\nsh: not a status\n✓ nor this\nEOF\n✓ status\nexport A=1\n";
        assert_eq!(
            filter_shell_script(script),
            "cat <<EOF\n\nsh: not a status\n✓ nor this\nEOF\nexport A=1\n"
        );
        let tabbed = "cat <<-'END'\n\tbash: data\n\tEND\nexport A=1\n";
        assert_eq!(filter_shell_script(tabbed), tabbed);
    }

    #[test]
    fn an_apostrophe_in_a_comment_does_not_open_a_quote() {
        let script = "# it's a comment\nsh: status\nexport A=1\n";
        assert_eq!(
            filter_shell_script(script),
            "# it's a comment\nexport A=1\n"
        );
    }
}
