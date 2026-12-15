//! `rscue version` subcommand implementation.

use rscue_loader::cueversion::LANGUAGE_VERSION;

use crate::error::CliError;
use crate::traits::{CliCommand, CliContext};

/// Executes `rscue version`.
#[derive(Copy, Clone, Debug, Default)]
pub struct VersionCommand;

impl VersionCommand {
    /// Formats the complete version banner string.
    #[must_use]
    pub fn format_version_info() -> String {
        let pkg_ver = env!("CARGO_PKG_VERSION");
        let target = option_env!("RSCUE_TARGET").unwrap_or("unknown");
        let rustc = option_env!("RSCUE_RUSTC_VERSION").unwrap_or("unknown");
        format!(
            "rscue version {pkg_ver}\n\nCUE language version {LANGUAGE_VERSION}\n\nRust version {rustc}\n          OS {}\n        ARCH {}\n      TARGET {target}\n",
            std::env::consts::OS,
            std::env::consts::ARCH,
        )
    }
}

impl CliCommand for VersionCommand {
    fn name(&self) -> &'static str {
        "version"
    }

    fn execute(&self, ctx: &mut CliContext<'_>) -> Result<i32, CliError> {
        let text = Self::format_version_info();
        ctx.stdout.write_str(&text)?;
        ctx.stdout.flush()?;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::RichDiagnosticRenderer;
    use crate::output::BufferSink;
    use crate::traits::CliContextNewArgs;
    use std::path::PathBuf;

    #[test]
    fn version_command_prints_version_and_target_metadata() {
        let mut stdout = BufferSink::new();
        let mut stderr = BufferSink::new();
        let renderer = RichDiagnosticRenderer::new();
        let mut ctx = CliContext::new(CliContextNewArgs {
            work_dir: PathBuf::from("."),
            stdout: &mut stdout,
            stderr: &mut stderr,
            diag_renderer: &renderer,
        });

        let code = VersionCommand.execute(&mut ctx).unwrap();
        assert_eq!(code, 0);
        let out = stdout.into_string().unwrap();
        assert!(out.contains(concat!("rscue version ", env!("CARGO_PKG_VERSION"))));
        assert!(out.contains("CUE language version v0.18.0"));
        assert!(out.contains("Rust version"));
        assert!(out.contains("TARGET"));
    }
}
