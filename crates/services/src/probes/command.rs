//! External command readiness probe.
//!
//! Spawns a command and checks exit code 0 = ready.

use std::path::PathBuf;

use async_trait::async_trait;
use tokio::process::Command;

use super::{ProbeOutcome, ProbeRunner};

/// Probes readiness by running an external command.
pub struct CommandProbe {
    command: String,
    args: Vec<String>,
    working_dir: PathBuf,
}

impl CommandProbe {
    /// Create a new command probe that runs in `working_dir`.
    #[must_use]
    pub fn new(command: String, args: Vec<String>, working_dir: PathBuf) -> Self {
        Self {
            command,
            args,
            working_dir,
        }
    }
}

#[async_trait]
impl ProbeRunner for CommandProbe {
    async fn check(&self) -> ProbeOutcome {
        let result = Command::new(&self.command)
            .args(&self.args)
            .current_dir(&self.working_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // The probe loop drops a check that outlives the deadline; the
            // process goes with it instead of running on unowned.
            .kill_on_drop(true)
            .status()
            .await;

        match result {
            Ok(status) if status.success() => ProbeOutcome::Ready,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ProbeOutcome::Fatal(format!("probe command not found: {}", self.command))
            }
            Ok(_) | Err(_) => ProbeOutcome::NotReady,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_command_probe_ready() {
        let probe = CommandProbe::new("true".to_string(), vec![], PathBuf::from("."));
        let result = probe.check().await;
        assert!(matches!(result, ProbeOutcome::Ready));
    }

    #[tokio::test]
    async fn test_command_probe_not_ready() {
        let probe = CommandProbe::new("false".to_string(), vec![], PathBuf::from("."));
        let result = probe.check().await;
        assert!(matches!(result, ProbeOutcome::NotReady));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_check_kills_its_command() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("finished");
        let probe = CommandProbe::new(
            "sh".to_string(),
            vec![
                "-c".to_string(),
                format!("sleep 0.4; touch {}", marker.display()),
            ],
            dir.path().to_path_buf(),
        );
        let outcome =
            tokio::time::timeout(std::time::Duration::from_millis(50), probe.check()).await;
        assert!(outcome.is_err(), "the check should still be running");
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert!(!marker.exists(), "the command outlived its check");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_relative_path_is_read_from_the_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ready"), "").unwrap();
        let probe = |working_dir: PathBuf| {
            CommandProbe::new(
                "test".to_string(),
                vec!["-f".to_string(), "ready".to_string()],
                working_dir,
            )
        };
        assert!(matches!(
            probe(dir.path().to_path_buf()).check().await,
            ProbeOutcome::Ready
        ));
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(matches!(
            probe(elsewhere.path().to_path_buf()).check().await,
            ProbeOutcome::NotReady
        ));
    }

    #[tokio::test]
    async fn test_command_probe_not_found() {
        let probe = CommandProbe::new(
            "nonexistent_command_xyz".to_string(),
            vec![],
            PathBuf::from("."),
        );
        let result = probe.check().await;
        assert!(matches!(result, ProbeOutcome::Fatal(_)));
    }
}
