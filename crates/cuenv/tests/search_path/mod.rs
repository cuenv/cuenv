//! Gives the tasks of a test project the test's own `PATH`.
//!
//! A hermetic task receives only what it names in its own `env`, and a
//! `PATH` of the usual system directories when it names none. Those hold no
//! `cp`, `cat` or `mkdir` in the Nix build sandbox, so every task of a
//! fixture project pulls a `PATH` variable that holds the test's.

use std::error::Error;
use std::fmt::Write;

/// `content`, a project's CUE, with a `PATH` variable and a pull of it in each
/// task that has a `command`.
///
/// A line that starts a field `command:` begins a task of the fixture: the
/// secrets and references that also have a command are written on one line,
/// and the hooks of a project are left alone.
pub fn declare_search_path(content: &str) -> Result<String, Box<dyn Error>> {
    let search_path = std::env::var("PATH").unwrap_or_default();
    let mut project = String::with_capacity(content.len());
    let mut in_hooks = false;
    for line in content.lines() {
        let command = line.trim_start();
        if !line.starts_with(char::is_whitespace) && line != "}" {
            in_hooks = line.starts_with("hooks:");
        }
        if !in_hooks && command.starts_with("command: ") {
            let indentation = &line[..line.len() - command.len()];
            project.push_str(indentation);
            project.push_str("env: PATH: vars.PATH\n");
        }
        project.push_str(line);
        project.push('\n');
    }
    write!(
        project,
        "\nvars: PATH: {}\n",
        serde_json::to_string(&search_path)?
    )?;
    Ok(project)
}
