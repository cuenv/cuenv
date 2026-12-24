//! Session state management for running services.
//!
//! Persists service state under `.cuenv/run/<project-hash>/` for
//! `cuenv ps`, `cuenv logs`, `cuenv down`, and `cuenv restart`.

use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use cuenv_core::manifest::ServicePort;

use crate::lifecycle::ServiceLifecycle;

/// Top-level session metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Schema version (for forward compat).
    pub version: u32,
    /// When the session started.
    pub started_at: DateTime<Utc>,
    /// PID of the `cuenv up` controller process.
    pub controller_pid: u32,
    /// Canonical project path.
    pub project_path: String,
    /// Project name from CUE.
    pub project_name: String,
}

/// Per-service state persisted to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceState {
    /// Service name.
    pub name: String,
    /// Current lifecycle state.
    pub lifecycle: ServiceLifecycle,
    /// Service process PID (if running).
    pub pid: Option<u32>,
    /// When the service was first started.
    pub started_at: Option<DateTime<Utc>>,
    /// When the service became ready.
    pub ready_at: Option<DateTime<Utc>>,
    /// Number of restarts in current session.
    pub restarts: u32,
    /// Last exit code.
    pub exit_code: Option<i32>,
    /// Last error message.
    pub error: Option<String>,
    /// Declared ports for this service (from CUE definition).
    #[serde(default)]
    pub ports: Vec<ServicePort>,
}

/// Manages session state on disk.
///
/// Ownership of a project's session is an exclusive advisory lock on a
/// `<hash>.lock` file next to the session directory, taken by `cuenv up` in
/// [`SessionManager::create`] and held until the controller exits. The kernel
/// drops the lock when the process dies, so a session is live exactly while
/// its lock is held. This replaces probing the PID recorded in
/// `session.json`, which let two controllers start together, signalled
/// whatever process had inherited a dead controller's PID, and refused to
/// start while one did. `specs/quint/service_session.qnt` models both.
pub struct SessionManager {
    root: PathBuf,
    /// Held by the controller that created the session; `None` for the
    /// read-only views `load` returns to `ps`, `logs`, `down` and `restart`.
    _lock: Option<File>,
}

/// Result of asking a persisted service session to shut down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownRequestOutcome {
    /// The controller held the session and acknowledged the request.
    Acknowledged {
        /// PID of the `cuenv up` controller process.
        controller_pid: u32,
    },
    /// The persisted controller PID no longer exists.
    Stale {
        /// PID recorded in the persisted session.
        controller_pid: u32,
    },
}

#[derive(Debug, Clone, Copy)]
enum ServiceControlRequest {
    Restart,
    Stop,
}

impl ServiceControlRequest {
    fn directory(self) -> &'static str {
        match self {
            Self::Restart => "restart",
            Self::Stop => "stop",
        }
    }
}

impl SessionManager {
    /// Create a new session for a project, writing `session.json`.
    ///
    /// Fails if an existing session is corrupt or its controller PID is still alive.
    ///
    /// # Errors
    ///
    /// Returns an error if the session metadata is corrupt, the session directory
    /// can't be created, or a live session exists.
    pub fn create(project_path: &Path, project_name: &str) -> crate::Result<Self> {
        let root = session_dir(project_path);
        let lock_path = lock_path(&root);
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Owning the lock proves no other controller is live, so whatever a
        // session directory holds is left over from one that exited.
        let lock = open_lock_file(&lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let owner = Self::load_info(&root).map_or_else(
                    |_| String::new(),
                    |info| format!(" (PID {})", info.controller_pid),
                );
                return Err(crate::Error::Session {
                    message: format!("another cuenv up session is running{owner}"),
                    help: Some("Run `cuenv down` first, or kill the existing process".into()),
                });
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }

        if root.join("session.json").exists() {
            // Unreadable metadata is kept for the user to inspect.
            Self::load_info(&root)?;
            // Stale session — clean up
            let _ = fs::remove_dir_all(&root);
        }

        fs::create_dir_all(root.join("state"))?;
        fs::create_dir_all(root.join("logs"))?;
        fs::create_dir_all(root.join("control").join("restart"))?;
        fs::create_dir_all(root.join("control").join("stop"))?;

        let info = SessionInfo {
            version: 1,
            started_at: Utc::now(),
            controller_pid: std::process::id(),
            project_path: project_path.to_string_lossy().into_owned(),
            project_name: project_name.to_string(),
        };

        let json = serde_json::to_string_pretty(&info)
            .map_err(|e| crate::Error::session(format!("failed to serialize session: {e}")))?;
        // Readers must never see a half-written file.
        let staged = root.join("session.json.tmp");
        fs::write(&staged, json)?;
        fs::rename(&staged, root.join("session.json"))?;

        Ok(Self {
            root,
            _lock: Some(lock),
        })
    }

    /// Load an existing session.
    ///
    /// # Errors
    ///
    /// Returns an error if no session exists or the session file is corrupt.
    pub fn load(project_path: &Path) -> crate::Result<Self> {
        let root = session_dir(project_path);
        if !root.join("session.json").exists() {
            return Err(crate::Error::Session {
                message: "no active session found".to_string(),
                help: Some("Run `cuenv up` first to start services".into()),
            });
        }
        Ok(Self { root, _lock: None })
    }

    /// Read session info.
    ///
    /// # Errors
    ///
    /// Returns an error if the session file can't be read.
    pub fn info(&self) -> crate::Result<SessionInfo> {
        Self::load_info(&self.root)
    }

    /// Whether a session controller still owns this session.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.info().is_ok() && controller_holds_lock(&self.root)
    }

    /// Request graceful shutdown of the session controller and wait for it
    /// to acknowledge.
    ///
    /// The request is a marker in the session's control directory naming the
    /// controller it is for (its PID and start time), which the controller
    /// consumes. No signal is sent to a process id read from disk: that id
    /// can be reused by an unrelated process, or by a newer controller,
    /// between reading it and acting on it. A marker for a controller that
    /// has since been replaced is discarded by its successor, so the worst
    /// outcome of that race is a request nobody acknowledges.
    ///
    /// # Errors
    ///
    /// Returns an error if session metadata cannot be read, whether a
    /// controller holds the session cannot be determined, the marker cannot
    /// be written, or the controller does not acknowledge in time.
    pub fn request_shutdown(&self) -> crate::Result<ShutdownRequestOutcome> {
        self.request_shutdown_within(SHUTDOWN_ACKNOWLEDGEMENT_TIMEOUT)
    }

    /// [`Self::request_shutdown`] with a chosen acknowledgement deadline.
    ///
    /// # Errors
    ///
    /// As [`Self::request_shutdown`].
    pub fn request_shutdown_within(
        &self,
        acknowledgement: Duration,
    ) -> crate::Result<ShutdownRequestOutcome> {
        let info = self.info()?;
        match probe_controller_lock(&self.root) {
            LockProbe::Free => {
                return Ok(ShutdownRequestOutcome::Stale {
                    controller_pid: info.controller_pid,
                });
            }
            LockProbe::Unknown(error) => {
                return Err(crate::Error::Session {
                    message: format!(
                        "cannot tell whether the controller of this session is running: {error}"
                    ),
                    help: Some("No shutdown was requested. Check `cuenv ps`.".into()),
                });
            }
            LockProbe::Held => {}
        }

        let path = self.shutdown_request_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let request = serde_json::to_string(&ShutdownRequest::for_session(&info))
            .map_err(|e| crate::Error::session(format!("serialize failed: {e}")))?;
        fs::write(&path, request)?;

        let deadline = Instant::now() + acknowledgement;
        loop {
            if !path.exists() {
                return Ok(ShutdownRequestOutcome::Acknowledged {
                    controller_pid: info.controller_pid,
                });
            }
            if Instant::now() >= deadline {
                // Leave no request behind that a later controller could mistake
                // for its own.
                let _ = fs::remove_file(&path);
                return Err(crate::Error::Session {
                    message: format!(
                        "the controller (PID {}) did not acknowledge the shutdown request",
                        info.controller_pid
                    ),
                    help: Some(
                        "It may be busy or hung. Stop it from its terminal; nothing was signalled."
                            .into(),
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Consume a queued whole-session shutdown request addressed to this
    /// controller. A request addressed to another controller is discarded.
    ///
    /// # Errors
    ///
    /// Returns an error if the request exists but cannot be read or removed.
    pub fn take_shutdown_request(&self) -> crate::Result<bool> {
        let path = self.shutdown_request_path();
        let data = match fs::read_to_string(&path) {
            Ok(data) => data,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let mine = ShutdownRequest::for_session(&self.info()?);
        match fs::remove_file(&path) {
            Ok(()) => {}
            // Someone else consumed it first.
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        Ok(serde_json::from_str::<ShutdownRequest>(&data).is_ok_and(|request| request == mine))
    }

    fn shutdown_request_path(&self) -> PathBuf {
        self.root.join("control").join("shutdown.request")
    }

    /// Queue a restart request for a running service supervisor.
    ///
    /// # Errors
    ///
    /// Returns an error if the control directory or request marker cannot be written.
    pub fn request_service_restart(&self, name: &str) -> crate::Result<()> {
        self.request_service_control(ServiceControlRequest::Restart, name)
    }

    /// Consume a queued restart request for a service.
    ///
    /// # Errors
    ///
    /// Returns an error if the request marker exists but cannot be removed.
    pub fn take_service_restart_request(&self, name: &str) -> crate::Result<bool> {
        self.take_service_control_request(ServiceControlRequest::Restart, name)
    }

    /// Queue a stop request for a running service supervisor.
    ///
    /// # Errors
    ///
    /// Returns an error if the control directory or request marker cannot be written.
    pub fn request_service_stop(&self, name: &str) -> crate::Result<()> {
        self.request_service_control(ServiceControlRequest::Stop, name)
    }

    /// Consume a queued stop request for a service.
    ///
    /// # Errors
    ///
    /// Returns an error if the request marker exists but cannot be removed.
    pub fn take_service_stop_request(&self, name: &str) -> crate::Result<bool> {
        self.take_service_control_request(ServiceControlRequest::Stop, name)
    }

    /// Update a service's state.
    ///
    /// # Errors
    ///
    /// Returns an error if the state file can't be written.
    pub fn update_service(&self, state: &ServiceState) -> crate::Result<()> {
        let path = self
            .root
            .join("state")
            .join(format!("{}.json", path_component(&state.name)));
        let json = serde_json::to_string_pretty(state)
            .map_err(|e| crate::Error::session(format!("serialize failed: {e}")))?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Read a service's state.
    ///
    /// # Errors
    ///
    /// Returns an error if the state file can't be read or parsed.
    pub fn read_service(&self, name: &str) -> crate::Result<ServiceState> {
        let path = self
            .root
            .join("state")
            .join(format!("{}.json", path_component(name)));
        let data = fs::read_to_string(&path)?;
        serde_json::from_str(&data)
            .map_err(|e| crate::Error::session(format!("failed to parse state for {name}: {e}")))
    }

    /// List all services with persisted state.
    ///
    /// # Errors
    ///
    /// Returns an error if the state directory can't be read.
    pub fn list_services(&self) -> crate::Result<Vec<ServiceState>> {
        let state_dir = self.root.join("state");
        if !state_dir.exists() {
            return Ok(Vec::new());
        }

        let mut services = Vec::new();
        for entry in fs::read_dir(state_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                let data = fs::read_to_string(&path)?;
                if let Ok(state) = serde_json::from_str::<ServiceState>(&data) {
                    services.push(state);
                }
            }
        }
        Ok(services)
    }

    /// Append a line to a service's log file.
    ///
    /// # Errors
    ///
    /// Returns an error if the log file can't be written.
    pub fn append_log(&self, name: &str, line: &str) -> crate::Result<()> {
        use std::io::Write;
        let path = self.log_path(name);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{line}")?;
        Ok(())
    }

    /// Get the log file path for a service.
    #[must_use]
    pub fn log_path(&self, name: &str) -> PathBuf {
        self.root
            .join("logs")
            .join(format!("{}.log", path_component(name)))
    }

    /// Get the session root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Remove the session directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory can't be removed.
    pub fn cleanup(&self) -> crate::Result<()> {
        if self.root.exists() {
            fs::remove_dir_all(&self.root)?;
        }
        Ok(())
    }

    fn load_info(root: &Path) -> crate::Result<SessionInfo> {
        let data = fs::read_to_string(root.join("session.json"))?;
        let info: SessionInfo = serde_json::from_str(&data)
            .map_err(|e| crate::Error::session(format!("corrupt session.json: {e}")))?;
        if info.controller_pid == 0 {
            return Err(crate::Error::session(
                "corrupt session.json: controller PID must be greater than zero",
            ));
        }
        #[cfg(unix)]
        if i32::try_from(info.controller_pid).is_err() {
            return Err(crate::Error::session(format!(
                "corrupt session.json: controller PID {} does not fit platform pid_t",
                info.controller_pid
            )));
        }
        Ok(info)
    }

    fn request_service_control(
        &self,
        request: ServiceControlRequest,
        name: &str,
    ) -> crate::Result<()> {
        fs::create_dir_all(self.control_request_dir(request))?;
        fs::write(
            self.control_request_path(request, name),
            Utc::now().to_rfc3339(),
        )?;
        Ok(())
    }

    fn take_service_control_request(
        &self,
        request: ServiceControlRequest,
        name: &str,
    ) -> crate::Result<bool> {
        match fs::remove_file(self.control_request_path(request, name)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn control_request_dir(&self, request: ServiceControlRequest) -> PathBuf {
        self.root.join("control").join(request.directory())
    }

    fn control_request_path(&self, request: ServiceControlRequest, name: &str) -> PathBuf {
        self.control_request_dir(request)
            .join(format!("{}.request", path_component(name)))
    }
}

/// Compute the session directory for a project path.
fn session_dir(project_path: &Path) -> PathBuf {
    let canonical = project_path
        .canonicalize()
        .unwrap_or_else(|_| project_path.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let hash = hex::encode(hasher.finalize());
    let short_hash = &hash[..16];

    // Use .cuenv/run/ relative to the project root
    project_path.join(".cuenv").join("run").join(short_hash)
}

/// The lock file that carries ownership of the session in `root`. It sits
/// beside the session directory, which stale-session cleanup removes.
fn lock_path(root: &Path) -> PathBuf {
    root.with_extension("lock")
}

fn open_lock_file(path: &Path) -> crate::Result<File> {
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

/// What probing a session's ownership lock found.
enum LockProbe {
    /// Nobody holds it: the session is left over from a controller that exited.
    Free,
    /// A controller holds it.
    Held,
    /// The probe could not say. Neither conclusion is safe to act on.
    Unknown(std::io::Error),
}

/// Probe the ownership lock of the session in `root`.
fn probe_controller_lock(root: &Path) -> LockProbe {
    let file = match File::options().read(true).write(true).open(lock_path(root)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return LockProbe::Free,
        Err(error) => return LockProbe::Unknown(error),
    };
    match file.try_lock() {
        Ok(()) => {
            // The probe took the lock: nobody else holds it.
            let _ = file.unlock();
            LockProbe::Free
        }
        Err(TryLockError::WouldBlock) => LockProbe::Held,
        Err(TryLockError::Error(error)) => LockProbe::Unknown(error),
    }
}

/// Whether some process holds the ownership lock of the session in `root`.
///
/// A probe that cannot say counts as held: removing a live controller's
/// session is worse than keeping a stale one.
fn controller_holds_lock(root: &Path) -> bool {
    !matches!(probe_controller_lock(root), LockProbe::Free)
}

/// How long `cuenv down` waits for a controller to take a shutdown request.
const SHUTDOWN_ACKNOWLEDGEMENT_TIMEOUT: Duration = Duration::from_secs(10);

/// A whole-session shutdown request, addressed to one controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ShutdownRequest {
    controller_pid: u32,
    started_at: DateTime<Utc>,
}

impl ShutdownRequest {
    fn for_session(info: &SessionInfo) -> Self {
        Self {
            controller_pid: info.controller_pid,
            started_at: info.started_at,
        }
    }
}

/// A service name as one safe file name component.
///
/// Service names are map keys of the project's CUE and may hold anything.
/// Joined into a path as they are, a separator, `..` or a leading dot would
/// reach outside the session directory or another service's files. Anything
/// but ASCII letters, digits, `_` and `-` is written `%XX` per byte (and `.`
/// too, so no name is `.` or `..` or starts a hidden file), which cannot
/// collide: `%` itself is encoded. Names that differ only by case still
/// share a file on a case-insensitive file system; the controller refuses
/// to start them (see `build_service_graph`).
fn path_component(name: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    if encoded.is_empty() {
        encoded.push('%');
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_dir_is_deterministic() {
        let path = Path::new("/tmp/test-project");
        let dir1 = session_dir(path);
        let dir2 = session_dir(path);
        assert_eq!(dir1, dir2);
    }

    #[test]
    fn test_session_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let project_path = dir.path();

        let session = SessionManager::create(project_path, "test-project").unwrap();
        let info = session.info().unwrap();
        assert_eq!(info.project_name, "test-project");
        assert_eq!(info.version, 1);
        assert_eq!(info.controller_pid, std::process::id());

        // Update service state
        let state = ServiceState {
            name: "db".to_string(),
            lifecycle: ServiceLifecycle::Ready,
            pid: Some(12345),
            started_at: Some(Utc::now()),
            ready_at: Some(Utc::now()),
            restarts: 0,
            exit_code: None,
            error: None,
            ports: vec![],
        };
        session.update_service(&state).unwrap();

        // Read back
        let loaded = session.read_service("db").unwrap();
        assert_eq!(loaded.name, "db");
        assert_eq!(loaded.lifecycle, ServiceLifecycle::Ready);
        assert_eq!(loaded.pid, Some(12345));

        // List services
        let all = session.list_services().unwrap();
        assert_eq!(all.len(), 1);

        // Append log
        session.append_log("db", "starting postgres").unwrap();
        session
            .append_log("db", "ready to accept connections")
            .unwrap();
        let log_content = fs::read_to_string(session.log_path("db")).unwrap();
        assert!(log_content.contains("starting postgres"));
        assert!(log_content.contains("ready to accept connections"));

        // Cleanup
        session.cleanup().unwrap();
        assert!(!session.root().exists());
    }

    #[test]
    fn a_session_is_alive_while_its_controller_holds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        let viewer = SessionManager::load(dir.path()).unwrap();
        assert!(viewer.is_alive());

        drop(session);
        assert!(!viewer.is_alive());
    }

    #[test]
    fn a_second_controller_is_refused_while_the_first_runs() {
        let dir = tempfile::tempdir().unwrap();
        let first = SessionManager::create(dir.path(), "first").unwrap();

        let Err(error) = SessionManager::create(dir.path(), "second") else {
            panic!("a live session must not be replaced");
        };
        assert!(error.to_string().contains("another cuenv up session"));
        assert!(error.to_string().contains(&std::process::id().to_string()));
        assert_eq!(first.info().unwrap().project_name, "first");

        // Once the first controller is gone, the next one takes over.
        drop(first);
        let second = SessionManager::create(dir.path(), "second").unwrap();
        assert_eq!(second.info().unwrap().project_name, "second");
    }

    #[test]
    fn a_live_process_at_the_recorded_pid_is_not_a_live_controller() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        // The controller is gone; its session.json names this very process,
        // as it would name an unrelated one that inherited the PID.
        drop(session);
        let viewer = SessionManager::load(dir.path()).unwrap();
        assert_eq!(viewer.info().unwrap().controller_pid, std::process::id());

        // `down` must not signal it (this test process would be interrupted),
        // and `up` must not be refused because of it.
        assert!(!viewer.is_alive());
        assert_eq!(
            viewer.request_shutdown().unwrap(),
            ShutdownRequestOutcome::Stale {
                controller_pid: std::process::id()
            }
        );
        SessionManager::create(dir.path(), "replacement").unwrap();
    }

    #[test]
    fn session_json_is_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        assert!(!session.root().join("session.json.tmp").exists());
        assert!(session.info().is_ok());
    }

    #[test]
    fn test_load_nonexistent_session() {
        let dir = tempfile::tempdir().unwrap();
        let result = SessionManager::load(dir.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_request_shutdown_reports_stale_controller() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        overwrite_controller_pid(&session, 999_999);
        drop(session);

        let session = SessionManager::load(dir.path()).unwrap();
        let outcome = session.request_shutdown().unwrap();
        assert_eq!(
            outcome,
            ShutdownRequestOutcome::Stale {
                controller_pid: 999_999
            }
        );
    }

    fn overwrite_controller_pid(session: &SessionManager, pid: u32) {
        let mut info = session.info().expect("read session metadata");
        info.controller_pid = pid;
        let json = serde_json::to_string_pretty(&info).expect("serialize session metadata");
        fs::write(session.root().join("session.json"), json).expect("write session metadata");
    }

    #[test]
    fn zero_controller_pid_is_corrupt_session_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        overwrite_controller_pid(&session, 0);

        let error = session.info().expect_err("zero PID is invalid");
        assert!(error.to_string().contains("corrupt session.json"));
        assert!(error.to_string().contains("controller PID"));
        assert!(!session.is_alive());
        assert!(session.root().join("session.json").exists());
    }

    #[test]
    fn creating_a_session_preserves_corrupt_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        let mut info = session.info().unwrap();
        info.controller_pid = 0;
        let zero_pid = serde_json::to_string(&info).unwrap();

        let path = session.root().join("session.json");
        drop(session);
        for metadata in [zero_pid, "{invalid json".to_string()] {
            fs::write(&path, &metadata).unwrap();
            let Err(error) = SessionManager::create(dir.path(), "replacement") else {
                panic!("corrupt session must not be replaced");
            };
            assert!(error.to_string().contains("corrupt session.json"));
            assert_eq!(fs::read_to_string(&path).unwrap(), metadata);
        }
    }

    #[test]
    fn creating_a_session_still_removes_a_stale_session() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        let stale_marker = session.root().join("stale-marker");
        fs::write(&stale_marker, "old session").unwrap();
        drop(session);

        let replacement = SessionManager::create(dir.path(), "replacement").unwrap();
        assert!(!stale_marker.exists());
        assert_eq!(
            replacement.info().unwrap().controller_pid,
            std::process::id()
        );
        assert_eq!(replacement.info().unwrap().project_name, "replacement");
    }

    #[cfg(unix)]
    #[test]
    fn out_of_range_controller_pid_is_preserved_as_corrupt_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        overwrite_controller_pid(&session, u32::MAX);
        let path = session.root().join("session.json");
        let metadata = fs::read_to_string(&path).unwrap();

        let error = session.request_shutdown().expect_err("PID must fit pid_t");
        assert!(error.to_string().contains("corrupt session.json"));
        assert!(error.to_string().contains("does not fit platform pid_t"));
        assert!(!session.is_alive());
        drop(session);
        let Err(error) = SessionManager::create(dir.path(), "replacement") else {
            panic!("out-of-range PID must not be treated as a stale session");
        };
        assert!(error.to_string().contains("corrupt session.json"));
        assert_eq!(fs::read_to_string(path).unwrap(), metadata);
    }

    #[test]
    fn test_service_restart_request_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();

        assert!(!session.take_service_restart_request("db").unwrap());

        session.request_service_restart("db").unwrap();
        assert!(session.take_service_restart_request("db").unwrap());
        assert!(!session.take_service_restart_request("db").unwrap());
    }

    #[test]
    fn test_service_stop_request_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();

        assert!(!session.take_service_stop_request("db").unwrap());

        session.request_service_stop("db").unwrap();
        assert!(session.take_service_stop_request("db").unwrap());
        assert!(!session.take_service_stop_request("db").unwrap());
    }

    #[test]
    fn service_names_are_one_safe_path_component() {
        for name in [
            "api",
            "API",
            "a/b",
            "../x",
            "..",
            ".",
            ".hidden",
            "a\\b",
            "/etc/passwd",
            "a%2Fb",
            "caf\u{e9}",
            "",
            "with space",
            "nul\0byte",
        ] {
            let component = path_component(name);
            assert!(!component.is_empty(), "{name:?}");
            assert!(
                component
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'%')),
                "{name:?} encoded as {component:?}"
            );
            assert!(!component.starts_with('.'), "{name:?}");
        }
        // Distinct names stay distinct, including the encoding's own marker.
        let names = ["a/b", "a%2Fb", "a%2fb", "ab", "a_b", "a-b", "%", ""];
        let encoded: std::collections::HashSet<_> =
            names.iter().map(|name| path_component(name)).collect();
        assert_eq!(encoded.len(), names.len());
        // Ordinary names read as they are.
        assert_eq!(path_component("api-server_2"), "api-server_2");
    }

    #[test]
    fn a_path_like_service_name_stays_inside_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionManager::create(dir.path(), "test-project").unwrap();
        for name in ["a/b", "../../escaped", "/abs", ".."] {
            session.append_log(name, "line").unwrap();
            session
                .update_service(&state_named(name, ServiceLifecycle::Ready))
                .unwrap();
            session.request_service_stop(name).unwrap();
            assert!(session.take_service_stop_request(name).unwrap());
            assert!(
                session
                    .log_path(name)
                    .starts_with(session.root().join("logs"))
            );
            assert_eq!(session.read_service(name).unwrap().name, name);
        }
        assert_eq!(session.list_services().unwrap().len(), 4);
        // Nothing was created outside the session directory.
        let run = session.root().parent().unwrap();
        let escaped: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .chain(fs::read_dir(run).unwrap())
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("escaped") || name == "abs")
            .collect();
        assert!(escaped.is_empty(), "{escaped:?}");
    }

    fn state_named(name: &str, lifecycle: ServiceLifecycle) -> ServiceState {
        ServiceState {
            name: name.to_string(),
            lifecycle,
            pid: None,
            started_at: None,
            ready_at: None,
            restarts: 0,
            exit_code: None,
            error: None,
            ports: Vec::new(),
        }
    }

    #[test]
    fn shutdown_is_a_request_the_controller_consumes() {
        let dir = tempfile::tempdir().unwrap();
        let controller = SessionManager::create(dir.path(), "test-project").unwrap();
        assert!(!controller.take_shutdown_request().unwrap());

        let viewer = SessionManager::load(dir.path()).unwrap();
        let acknowledged = std::thread::scope(|scope| {
            let request = scope.spawn(|| viewer.request_shutdown_within(Duration::from_secs(10)));
            while !controller.take_shutdown_request().unwrap() {
                std::thread::sleep(Duration::from_millis(10));
            }
            request.join().unwrap()
        });
        assert_eq!(
            acknowledged.unwrap(),
            ShutdownRequestOutcome::Acknowledged {
                controller_pid: std::process::id()
            }
        );
        assert!(!controller.take_shutdown_request().unwrap());
    }

    #[test]
    fn an_unacknowledged_shutdown_is_an_error_and_leaves_no_request() {
        let dir = tempfile::tempdir().unwrap();
        let controller = SessionManager::create(dir.path(), "test-project").unwrap();
        let viewer = SessionManager::load(dir.path()).unwrap();

        let error = viewer
            .request_shutdown_within(Duration::from_millis(100))
            .expect_err("nobody consumed the request");
        assert!(error.to_string().contains("did not acknowledge"));
        assert!(!controller.take_shutdown_request().unwrap());
    }

    #[test]
    fn a_shutdown_request_for_another_controller_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let controller = SessionManager::create(dir.path(), "test-project").unwrap();
        let mut info = controller.info().unwrap();
        info.started_at -= chrono::Duration::seconds(60);
        let request = serde_json::to_string(&ShutdownRequest::for_session(&info)).unwrap();
        fs::write(controller.shutdown_request_path(), request).unwrap();
        assert!(!controller.take_shutdown_request().unwrap());
        assert!(!controller.shutdown_request_path().exists());

        fs::write(controller.shutdown_request_path(), "not json").unwrap();
        assert!(!controller.take_shutdown_request().unwrap());
        assert!(!controller.shutdown_request_path().exists());
    }

    #[test]
    fn a_stale_session_gets_no_shutdown_request() {
        let dir = tempfile::tempdir().unwrap();
        let controller = SessionManager::create(dir.path(), "test-project").unwrap();
        let viewer = SessionManager::load(dir.path()).unwrap();
        drop(controller);

        let outcome = viewer.request_shutdown().unwrap();
        assert!(matches!(outcome, ShutdownRequestOutcome::Stale { .. }));
        assert!(!viewer.shutdown_request_path().exists());
    }

    #[test]
    fn a_lock_that_cannot_be_probed_is_not_taken_for_a_held_or_free_one() {
        let dir = tempfile::tempdir().unwrap();
        let controller = SessionManager::create(dir.path(), "test-project").unwrap();
        let viewer = SessionManager::load(dir.path()).unwrap();
        // A directory where the lock file should be: opening it for writing fails
        // with something other than "not found".
        let lock = lock_path(controller.root());
        drop(controller);
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();

        let error = viewer
            .request_shutdown()
            .expect_err("an unreadable lock must not read as free");
        assert!(error.to_string().contains("cannot tell whether"));
        assert!(!viewer.shutdown_request_path().exists());
    }
}
