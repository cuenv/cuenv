//! `cuenv release verify`: check that release binaries are portable.
//!
//! A binary built inside Nix can link against `/nix/store` and then runs only
//! where that store path exists. This command reads each binary's headers and
//! reports every reference that is not a system library.

use super::check::{Finding, ReleaseCheckReport};
use cuenv_release::portability_violations;
use std::path::Path;

/// Execute the `release verify` command.
///
/// # Errors
///
/// Returns an error when a file cannot be read. A binary that is not portable
/// is a finding in the report.
pub fn execute_release_verify(files: &[String]) -> cuenv_core::Result<ReleaseCheckReport> {
    let mut findings = Vec::with_capacity(files.len());
    for file in files {
        let bytes = std::fs::read(Path::new(file))
            .map_err(|e| cuenv_core::Error::configuration(format!("Failed to read {file}: {e}")))?;
        findings.push(match portability_violations(&bytes) {
            Ok(violations) if violations.is_empty() => {
                Finding::pass(format!("{file} links only to system libraries"))
            }
            Ok(violations) => Finding::fail(
                file.clone(),
                violations
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
            Err(reason) => Finding::fail(file.clone(), reason),
        });
    }
    Ok(ReleaseCheckReport {
        version: format!("{} binaries", files.len()),
        findings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_not_an_executable_is_a_failed_finding() {
        let temp = tempfile::TempDir::new().unwrap();
        let script = temp.path().join("tool");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();

        let report = execute_release_verify(&[script.display().to_string()]).unwrap();

        assert!(!report.passed());
        assert!(report.render().contains("not an ELF or Mach-O executable"));
    }

    #[test]
    fn a_missing_file_is_an_error() {
        assert!(execute_release_verify(&["/nonexistent/cuenv-linux-x64".to_string()]).is_err());
    }

    #[test]
    fn this_test_executable_is_read() {
        // The running test binary is a real executable of this machine, so its
        // headers must parse, whatever it links.
        let exe = std::env::current_exe().unwrap().display().to_string();
        assert!(execute_release_verify(&[exe]).is_ok());
    }
}
