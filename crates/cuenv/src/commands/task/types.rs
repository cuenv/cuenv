//! Task execution request types
//!
//! Defines structured types for task execution parameters, replacing
//! the 16-parameter function signature with a single request struct.

use std::fmt;

use crate::commands::CommandExecutor;
use cuenv_core::{DryRun, OutputCapture};

use super::graph_view::GraphOptions;

/// Request to execute a task or set of tasks.
///
/// This struct groups all parameters needed for task execution,
/// replacing the 16-parameter `execute_task` signature with a
/// single, structured request.
#[derive(Clone)]
pub struct TaskExecutionRequest<'request> {
    /// Path to the directory containing the CUE configuration
    pub path: String,

    /// CUE package name to evaluate
    pub package: String,

    /// How to select which task(s) to run
    pub selection: TaskSelection,

    /// Environment name to use (if any)
    pub environment: Option<String>,

    /// Output configuration
    pub output: OutputConfig,

    /// Execution mode (TUI vs simple)
    pub execution_mode: ExecutionMode,

    /// Skip executing task dependencies (for CI orchestrators that handle deps externally)
    pub skip_dependencies: bool,

    /// When `true`, a failing task does not abort the run. Its dependents
    /// in later parallel groups are emitted as `task.skipped` (with a
    /// `DependencyFailed` reason) and independent sibling chains keep
    /// running. Matches the `ci.pipelines[*].continueOnError` semantic.
    pub continue_on_error: bool,

    /// Dry run mode: export DAG as JSON without executing
    pub dry_run: DryRun,

    /// Affected-file filtering mode (`--affected` / `--from <REF>`).
    pub affected: AffectedFilter,

    /// Draw the task graph instead of running it.
    pub graph: Option<GraphOptions>,

    /// Executor for cached module evaluation (required - single CUE eval per process)
    pub executor: &'request CommandExecutor,
}

/// Affected-task filtering mode for `cuenv task`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AffectedFilter {
    /// Run all selected tasks without affected-file filtering.
    #[default]
    All,
    /// Only run tasks affected by changed files (uncommitted changes vs `HEAD`,
    /// or committed + uncommitted changes since `from`).
    Affected {
        /// Optional git ref to compare against (merge-base with `HEAD`).
        from: Option<String>,
    },
}

impl AffectedFilter {
    /// Whether affected-task filtering is active.
    #[must_use]
    pub const fn is_affected(&self) -> bool {
        matches!(self, Self::Affected { .. })
    }

    /// Optional base git ref when affected filtering is active.
    #[must_use]
    pub fn base_ref(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Affected { from } => from.as_deref(),
        }
    }
}

impl fmt::Debug for TaskExecutionRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskExecutionRequest")
            .field("path", &self.path)
            .field("package", &self.package)
            .field("selection", &self.selection)
            .field("environment", &self.environment)
            .field("output", &self.output)
            .field("execution_mode", &self.execution_mode)
            .field("skip_dependencies", &self.skip_dependencies)
            .field("continue_on_error", &self.continue_on_error)
            .field("dry_run", &self.dry_run)
            .field("affected", &self.affected)
            .field("graph", &self.graph)
            .field("executor", &"<CommandExecutor>")
            .finish()
    }
}

/// How to select which task(s) to execute.
///
/// These variants are mutually exclusive - you can only use one
/// selection mode per execution request.
#[derive(Debug, Clone, Default)]
pub enum TaskSelection {
    /// Execute a specific named task with optional arguments.
    Named {
        /// The task name.
        name: String,
        /// Optional arguments to pass to the task.
        args: Vec<String>,
    },

    /// Execute all tasks matching the given labels (AND semantics)
    Labels(Vec<String>),

    /// List all available tasks (no execution)
    #[default]
    List,

    /// Interactively pick a task to run
    Interactive,
}

/// Configuration for output formatting and capture.
#[derive(Debug, Clone)]
pub struct OutputConfig {
    /// Output format: "simple", "json", "text", etc.
    pub format: String,

    /// Whether to capture stdout/stderr instead of streaming
    pub capture_output: OutputCapture,

    /// Show help for the task instead of executing
    pub help: bool,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            format: "simple".to_string(),
            capture_output: OutputCapture::Capture,
            help: false,
        }
    }
}

/// Execution mode for task running.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Standard execution with simple output
    #[default]
    Simple,

    /// Rich TUI mode with interactive display
    Tui,
}

/// Project location and CUE package for a task request.
#[derive(Debug, Clone)]
pub struct TaskLocation {
    /// Project directory.
    pub path: String,
    /// CUE package name.
    pub package: String,
}

impl TaskLocation {
    /// Construct a task location from a directory and package name.
    #[must_use]
    pub fn new(path: impl Into<String>, package: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            package: package.into(),
        }
    }
}

impl<'request> TaskExecutionRequest<'request> {
    /// Create a new request for listing tasks.
    #[must_use]
    pub fn list(
        path: impl Into<String>,
        package: impl Into<String>,
        executor: &'request CommandExecutor,
    ) -> Self {
        Self {
            path: path.into(),
            package: package.into(),
            selection: TaskSelection::List,
            environment: None,
            output: OutputConfig::default(),
            execution_mode: ExecutionMode::default(),
            skip_dependencies: false,
            continue_on_error: false,
            dry_run: DryRun::No,
            graph: None,
            affected: AffectedFilter::All,
            executor,
        }
    }

    /// Create a new request for executing a named task.
    #[must_use]
    pub fn named(
        location: TaskLocation,
        task_name: impl Into<String>,
        executor: &'request CommandExecutor,
    ) -> Self {
        Self {
            path: location.path,
            package: location.package,
            selection: TaskSelection::Named {
                name: task_name.into(),
                args: Vec::new(),
            },
            environment: None,
            output: OutputConfig::default(),
            execution_mode: ExecutionMode::default(),
            skip_dependencies: false,
            continue_on_error: false,
            dry_run: DryRun::No,
            graph: None,
            affected: AffectedFilter::All,
            executor,
        }
    }

    /// Create a new request for executing tasks matching labels.
    #[must_use]
    pub fn labels(
        location: TaskLocation,
        labels: Vec<String>,
        executor: &'request CommandExecutor,
    ) -> Self {
        Self {
            path: location.path,
            package: location.package,
            selection: TaskSelection::Labels(labels),
            environment: None,
            output: OutputConfig::default(),
            execution_mode: ExecutionMode::default(),
            skip_dependencies: false,
            continue_on_error: false,
            dry_run: DryRun::No,
            graph: None,
            affected: AffectedFilter::All,
            executor,
        }
    }

    /// Create a new request for interactive task selection.
    #[must_use]
    pub fn interactive(
        path: impl Into<String>,
        package: impl Into<String>,
        executor: &'request CommandExecutor,
    ) -> Self {
        Self {
            path: path.into(),
            package: package.into(),
            selection: TaskSelection::Interactive,
            environment: None,
            output: OutputConfig::default(),
            execution_mode: ExecutionMode::default(),
            skip_dependencies: false,
            continue_on_error: false,
            dry_run: DryRun::No,
            graph: None,
            affected: AffectedFilter::All,
            executor,
        }
    }

    /// Set task arguments (for named task selection).
    #[must_use]
    pub fn with_args(mut self, args: Vec<String>) -> Self {
        if let TaskSelection::Named { name, .. } = self.selection {
            self.selection = TaskSelection::Named { name, args };
        }
        self
    }

    /// Set the environment name.
    #[must_use]
    pub fn with_environment(mut self, env: impl Into<String>) -> Self {
        self.environment = Some(env.into());
        self
    }

    /// Set the output format.
    #[must_use]
    pub fn with_format(mut self, format: impl Into<String>) -> Self {
        self.output.format = format.into();
        self
    }

    /// Enable output capture.
    #[must_use]
    pub const fn with_capture(mut self) -> Self {
        self.output.capture_output = OutputCapture::Capture;
        self
    }

    /// Enable TUI mode.
    #[must_use]
    pub const fn with_tui(mut self) -> Self {
        self.execution_mode = ExecutionMode::Tui;
        self
    }

    /// Enable help mode.
    #[must_use]
    pub const fn with_help(mut self) -> Self {
        self.output.help = true;
        self
    }

    /// Skip executing task dependencies.
    #[must_use]
    pub const fn with_skip_dependencies(mut self) -> Self {
        self.skip_dependencies = true;
        self
    }

    /// Don't abort on the first failure; mark dependents as Skipped and
    /// keep independent siblings running. Mirrors CI's `continueOnError`.
    #[must_use]
    pub const fn with_continue_on_error(mut self) -> Self {
        self.continue_on_error = true;
        self
    }

    /// Enable dry run mode (export DAG as JSON without executing).
    #[must_use]
    pub const fn with_dry_run(mut self) -> Self {
        self.dry_run = DryRun::Yes;
        self
    }

    /// Draw the task graph instead of running it.
    #[must_use]
    pub const fn with_graph(mut self, options: GraphOptions) -> Self {
        self.graph = Some(options);
        self
    }

    /// Filter selected tasks to only those affected by changed files.
    #[must_use]
    pub fn with_affected(mut self, from: Option<String>) -> Self {
        self.affected = AffectedFilter::Affected { from };
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Create a test executor for unit tests.
    fn create_test_executor() -> CommandExecutor {
        CommandExecutor::new("cuenv".to_string())
    }

    #[test]
    fn test_request_list() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::list("./", "cuenv", &executor);
        assert_eq!(req.path, "./");
        assert_eq!(req.package, "cuenv");
        assert!(matches!(req.selection, TaskSelection::List));
    }

    #[test]
    fn test_request_named() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "build", &executor);
        assert!(matches!(
            req.selection,
            TaskSelection::Named { ref name, .. } if name == "build"
        ));
    }

    #[test]
    fn test_request_builder_methods() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "test", &executor)
            .with_args(vec!["--verbose".to_string()])
            .with_environment("dev")
            .with_format("json")
            .with_capture()
            .with_tui();

        assert_eq!(req.environment, Some("dev".to_string()));
        assert_eq!(req.output.format, "json");
        assert!(req.output.capture_output.should_capture());
        assert_eq!(req.execution_mode, ExecutionMode::Tui);

        if let TaskSelection::Named { args, .. } = &req.selection {
            assert_eq!(args, &vec!["--verbose".to_string()]);
        } else {
            panic!("Expected Named selection");
        }
    }

    #[test]
    fn test_named_task_with_args() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "build", &executor)
            .with_args(vec!["--release".to_string()])
            .with_environment("prod")
            .with_format("json")
            .with_capture();

        assert!(matches!(
            req.selection,
            TaskSelection::Named { ref name, ref args }
                if name == "build" && args == &vec!["--release".to_string()]
        ));
        assert_eq!(req.environment, Some("prod".to_string()));
        assert!(req.output.capture_output.should_capture());
    }

    #[test]
    fn test_tui_mode() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "build", &executor)
            .with_tui();

        assert_eq!(req.execution_mode, ExecutionMode::Tui);
    }

    #[test]
    fn test_skip_dependencies() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "build", &executor)
            .with_skip_dependencies();

        assert!(req.skip_dependencies);
    }

    #[test]
    fn test_request_labels() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::labels(
            TaskLocation::new("./", "cuenv"),
            vec!["ci".to_string(), "fast".to_string()],
            &executor,
        );
        assert!(matches!(
            req.selection,
            TaskSelection::Labels(ref labels) if labels == &vec!["ci".to_string(), "fast".to_string()]
        ));
    }

    #[test]
    fn test_request_interactive() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::interactive("./", "cuenv", &executor);
        assert!(matches!(req.selection, TaskSelection::Interactive));
    }

    #[test]
    fn test_with_help() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "build", &executor)
            .with_help();
        assert!(req.output.help);
    }

    #[test]
    fn test_output_config_default() {
        let config = OutputConfig::default();
        assert_eq!(config.format, "simple");
        assert!(config.capture_output.should_capture());
        assert!(!config.help);
    }

    #[test]
    fn test_execution_mode_default() {
        let mode = ExecutionMode::default();
        assert_eq!(mode, ExecutionMode::Simple);
    }

    #[test]
    fn test_task_selection_default() {
        let selection = TaskSelection::default();
        assert!(matches!(selection, TaskSelection::List));
    }

    #[test]
    fn test_request_debug() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::list("./", "cuenv", &executor);
        let debug = format!("{req:?}");
        assert!(debug.contains("TaskExecutionRequest"));
        assert!(debug.contains("path"));
        assert!(debug.contains("package"));
    }

    #[test]
    fn test_request_clone() {
        let executor = create_test_executor();
        let req = TaskExecutionRequest::named(TaskLocation::new("./", "cuenv"), "build", &executor)
            .with_environment("dev")
            .with_format("json");
        let cloned = req.clone();
        assert_eq!(cloned.path, "./");
        assert_eq!(cloned.package, "cuenv");
        assert_eq!(cloned.environment, Some("dev".to_string()));
        assert_eq!(cloned.output.format, "json");
    }

    #[test]
    fn test_output_config_clone() {
        let config = OutputConfig {
            format: "json".to_string(),
            capture_output: OutputCapture::Capture,
            help: true,
        };
        let cloned = config.clone();
        assert_eq!(cloned.format, "json");
        assert!(cloned.capture_output.should_capture());
    }

    #[test]
    fn test_execution_mode_clone() {
        let mode = ExecutionMode::Tui;
        let cloned = mode.clone();
        assert_eq!(cloned, ExecutionMode::Tui);
    }

    #[test]
    fn test_task_selection_clone() {
        let selection = TaskSelection::Named {
            name: "test".to_string(),
            args: vec!["arg1".to_string()],
        };
        let cloned = selection.clone();
        assert!(matches!(
            cloned,
            TaskSelection::Named { ref name, ref args }
                if name == "test" && args == &vec!["arg1".to_string()]
        ));
    }

    #[test]
    fn test_with_args_on_non_named_selection() {
        // with_args should be a no-op for non-Named selections
        let executor = create_test_executor();
        let req =
            TaskExecutionRequest::list("./", "cuenv", &executor).with_args(vec!["arg".to_string()]);
        assert!(matches!(req.selection, TaskSelection::List));
    }
}
