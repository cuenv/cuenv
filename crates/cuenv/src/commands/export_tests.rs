use super::EnvironmentDifference;
use cuenv_core::environment::EnvValue;
use cuenv_core::manifest::Project;
use cuenv_core::shell::Shell;
use cuenv_manifest::secrets::Secret;

use std::collections::HashMap;
use std::path::Path;

#[test]
fn test_escape_shell_value() {
    // Test basic string
    assert_eq!(super::escape_shell_value("simple"), "simple");

    // Test double quotes
    assert_eq!(
        super::escape_shell_value("hello \"world\""),
        "hello \\\"world\\\""
    );

    // Test backslashes
    assert_eq!(
        super::escape_shell_value("path\\to\\file"),
        "path\\\\to\\\\file"
    );

    // Test dollar signs
    assert_eq!(super::escape_shell_value("$HOME"), "\\$HOME");
    assert_eq!(super::escape_shell_value("test $var"), "test \\$var");

    // Test backticks
    assert_eq!(super::escape_shell_value("`command`"), "\\`command\\`");

    // Test multiple special characters
    assert_eq!(
        super::escape_shell_value("$HOME/path\\with\"quotes`and`backticks"),
        "\\$HOME/path\\\\with\\\"quotes\\`and\\`backticks"
    );

    // Test empty string
    assert_eq!(super::escape_shell_value(""), "");

    // Test string with newlines (not escaped)
    assert_eq!(super::escape_shell_value("line1\nline2"), "line1\nline2");

    // Test string with tabs (not escaped)
    assert_eq!(super::escape_shell_value("col1\tcol2"), "col1\tcol2");
}

#[test]
fn test_format_no_op_clears_state() {
    let bash = super::format_no_op(Shell::Bash);
    assert!(bash.contains("unset"));
    assert!(bash.contains("CUENV_PENDING_APPROVAL_DIR"));
    assert!(bash.contains("CUENV_LOADED_DIR"));
    assert!(bash.trim().ends_with(':'));

    let fish = super::format_no_op(Shell::Fish);
    assert!(fish.contains("set -e CUENV_PENDING_APPROVAL_DIR"));
    assert!(fish.contains("set -e CUENV_LOADED_DIR"));
    assert!(fish.trim().ends_with("true"));

    let zsh = super::format_no_op(Shell::Zsh);
    assert!(zsh.contains("unset"));
    assert!(zsh.contains("CUENV_PENDING_APPROVAL_DIR"));
    assert!(zsh.contains("CUENV_LOADED_DIR"));

    let pwsh = super::format_no_op(Shell::PowerShell);
    assert!(pwsh.contains("Remove-Item Env:CUENV_PENDING_APPROVAL_DIR"));
    assert!(pwsh.contains("Remove-Item Env:CUENV_LOADED_DIR"));
}

#[test]
fn test_format_not_allowed_emits_notice_and_clears_loaded() {
    let dir = Path::new("/tmp/project");
    let bash_notice = super::format_not_allowed(dir, Shell::Bash, 1);
    assert!(bash_notice.contains("cuenv detected env.cue"));
    assert!(bash_notice.contains("cuenv allow'")); // Simplified command
    assert!(bash_notice.contains("contains 1 hook"));
    assert!(bash_notice.contains("export CUENV_PENDING_APPROVAL_DIR="));
    assert!(bash_notice.contains("unset CUENV_LOADED_DIR"));

    let fish_notice = super::format_not_allowed(dir, Shell::Fish, 2);
    assert!(fish_notice.contains("set -gx CUENV_PENDING_APPROVAL_DIR"));
    assert!(fish_notice.contains("cuenv detected env.cue"));
    assert!(fish_notice.contains("contains 2 hooks"));
    assert!(fish_notice.contains("set -e CUENV_LOADED_DIR"));
}

#[test]
fn test_format_env_diff_exports_and_loaded_message() {
    let dir = Path::new("/tmp/project");
    let mut env = HashMap::new();
    env.insert("FOO".to_string(), "bar baz".to_string());
    env.insert("NUM".to_string(), "42".to_string());

    let bash = super::format_env_diff(dir, &env, Shell::Bash).unwrap();
    assert!(bash.contains("echo \"Project environment loaded\" >&2"));
    assert!(bash.contains("export CUENV_LOADED_DIR=\"/tmp/project\""));
    assert!(bash.contains("export FOO=\"bar baz\""));
    assert!(bash.contains("export NUM=\"42\""));

    let zsh = super::format_env_diff(dir, &env, Shell::Zsh).unwrap();
    assert!(zsh.contains("echo \"Project environment loaded\" >&2"));
    assert!(zsh.contains("export FOO=\"bar baz\""));

    let fish = super::format_env_diff(dir, &env, Shell::Fish).unwrap();
    assert!(fish.contains("echo \"Project environment loaded\" >&2"));
    assert!(fish.contains("set -gx CUENV_LOADED_DIR '/tmp/project'"));
    assert!(fish.contains("set -gx FOO 'bar baz'"));

    let pwsh = super::format_env_diff(dir, &env, Shell::PowerShell).unwrap();
    assert!(pwsh.contains("Write-Host 'Project environment loaded'"));
    assert!(pwsh.contains("$env:CUENV_LOADED_DIR = '/tmp/project'"));
    assert!(pwsh.contains("$env:FOO = 'bar baz'"));
}

#[test]
fn shell_output_rejects_invalid_and_reserved_identifiers() {
    for name in [
        "X;touch /tmp/pwn",
        "9INVALID",
        "CUENV_MANAGED_VARS",
        "CUENV_HOOK_SESSION",
        "fish_trace",
        "PS4",
        "BASH_ENV",
        "ENV",
        "LINENO",
        "PROMPT_COMMAND",
        "ZSH_DEBUG_CMD",
        "__cuenv_backup",
    ] {
        let env = HashMap::from([(name.to_string(), "value".to_string())]);
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell] {
            assert!(super::render_shell_assignments(&env, shell).is_err());
        }
    }
}

#[test]
fn shell_output_rejects_values_containing_nul() {
    let env = HashMap::from([("VALUE".to_string(), "before\0after".to_string())]);
    for shell in [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell] {
        assert!(super::render_shell_assignments(&env, shell).is_err());
    }
}

#[test]
fn powershell_assignments_quote_apostrophes_and_expansions_literally() {
    let env = HashMap::from([(
        "VALUE".to_string(),
        "a 'quote' and $(Write-Error injected)".to_string(),
    )]);
    let output = super::render_shell_assignments(&env, Shell::PowerShell).unwrap();
    assert_eq!(
        output,
        "$env:VALUE = 'a ''quote'' and $(Write-Error injected)'\n"
    );
}

#[test]
fn test_format_env_diff_with_unset() {
    let dir = Path::new("/tmp/project");
    let current = HashMap::from([
        ("A".to_string(), "1".to_string()),
        ("B".to_string(), "2".to_string()),
    ]);
    let previous = HashMap::from([
        ("A".to_string(), "old".to_string()),
        ("REMOVED".to_string(), "x".to_string()),
    ]);

    let out_bash = super::format_env_diff_with_unset(
        dir,
        EnvironmentDifference {
            current: current.clone(),
            previous: Some(&previous),
        },
        Shell::Bash,
    )
    .unwrap();
    assert!(out_bash.lines().any(|l| l == "unset REMOVED"));
    assert!(out_bash.contains("export A=\"1\""));
    assert!(out_bash.contains("echo \"Project environment loaded\""));

    let out_fish = super::format_env_diff_with_unset(
        dir,
        EnvironmentDifference {
            current: current.clone(),
            previous: Some(&previous),
        },
        Shell::Fish,
    )
    .unwrap();
    assert!(out_fish.lines().any(|l| l == "set -e REMOVED"));

    let out_pwsh = super::format_env_diff_with_unset(
        dir,
        EnvironmentDifference {
            current,
            previous: Some(&previous),
        },
        Shell::PowerShell,
    )
    .unwrap();
    assert!(out_pwsh.lines().any(|l| l == "Remove-Item Env:REMOVED"));
}

fn project_with_shell(shell: serde_json::Value) -> Project {
    Project {
        shell: Some(serde_json::from_value(shell).unwrap()),
        name: "test".to_string(),
        ..Project::default()
    }
}

#[test]
fn the_shell_receives_only_the_variables_it_pulls() {
    let mut cfg = project_with_shell(serde_json::json!({"env": {"PLAIN": "value"}}));
    cfg.vars.insert(
        "NOT_PULLED".to_string(),
        EnvValue::String("hidden".to_string()),
    );
    let directory = tempfile::tempdir().unwrap();

    let vars = super::shell_env_vars(&cfg, directory.path()).unwrap();

    assert_eq!(vars.get("PLAIN"), Some(&"value".to_string()));
    assert!(!vars.contains_key("NOT_PULLED"), "{vars:?}");
}

#[test]
fn the_shell_never_receives_secrets() {
    let secret = Secret::new("cmd".to_string(), vec!["arg".to_string()]);
    let mut cfg = project_with_shell(serde_json::json!({"env": {"PLAIN": "value"}}));
    cfg.shell
        .as_mut()
        .unwrap()
        .env
        .insert("SECRET".to_string(), EnvValue::Secret(secret));
    let directory = tempfile::tempdir().unwrap();

    let vars = super::shell_env_vars(&cfg, directory.path()).unwrap();

    assert_eq!(vars.get("PLAIN"), Some(&"value".to_string()));
    assert!(!vars.contains_key("SECRET"), "{vars:?}");
}

#[test]
fn a_project_without_a_shell_exports_no_variables() {
    let cfg = Project {
        name: "test".to_string(),
        ..Project::default()
    };
    let directory = tempfile::tempdir().unwrap();

    assert!(
        super::shell_env_vars(&cfg, directory.path())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn hook_variables_override_the_shell_variables() {
    let cfg = project_with_shell(serde_json::json!({
        "env": {"OVERRIDE": "base", "BASE_ONLY": "plain"},
    }));
    let hook_env = HashMap::from([
        ("OVERRIDE".to_string(), "hook".to_string()),
        ("HOOK_ONLY".to_string(), "x".to_string()),
    ]);

    let merged = super::collect_all_env_vars(&cfg, Path::new("."), &hook_env).unwrap();
    assert_eq!(merged.get("OVERRIDE"), Some(&"hook".to_string()));
    assert_eq!(merged.get("BASE_ONLY"), Some(&"plain".to_string()));
    assert_eq!(merged.get("HOOK_ONLY"), Some(&"x".to_string()));
}

#[test]
fn the_shell_receives_the_scoped_values_of_its_active_contexts() {
    let mut cfg = project_with_shell(serde_json::json!({
        "env": {
            "EDITOR_HINT": {"cuenvScopedVar": true, "default": "vi", "interactive": "hx"},
            "TASKS_ONLY": {"cuenvScopedVar": true, "tasks": "t"},
        },
    }));
    cfg.contexts = serde_json::from_value(serde_json::json!({
        "interactive": {"consumer": "shell"},
        "tasks": {"consumer": "task"},
    }))
    .unwrap();
    let directory = tempfile::tempdir().unwrap();

    let vars = super::shell_env_vars(&cfg, directory.path()).unwrap();

    assert_eq!(vars.get("EDITOR_HINT"), Some(&"hx".to_string()));
    assert!(!vars.contains_key("TASKS_ONLY"), "{vars:?}");
}
