//! Enhanced tracing configuration for cuenv CLI
//!
//! This module provides structured, contextual tracing with multiple output formats,
//! correlation IDs, performance instrumentation, and structured event capture.

use cuenv_events::{CuenvEventLayer, EventBus, EventReceiver, LogFormat, RedactingStderr};
use std::sync::{Mutex, OnceLock};
pub use tracing::Level;
use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, Registry};
use uuid::Uuid;

/// Global `EventBus` for the application.
/// Set during initialization and can be accessed from anywhere to subscribe to events.
static GLOBAL_EVENT_BUS: OnceLock<EventBus> = OnceLock::new();

/// Subscribe to the global event bus.
///
/// Returns `None` if the event bus hasn't been initialized yet (e.g., during tests
/// or if called before `init_tracing_with_events`).
#[must_use]
pub fn subscribe_global_events() -> Option<EventReceiver> {
    GLOBAL_EVENT_BUS.get().map(EventBus::subscribe)
}

/// Shut down the global event bus.
///
/// This must be called before the tokio runtime shuts down to prevent deadlocks.
/// After calling this, the forwarding task will exit and no more events can be sent.
///
/// This function is safe to call multiple times or if the event bus was never initialized.
pub fn shutdown_global_events() {
    if let Some(bus) = GLOBAL_EVENT_BUS.get() {
        bus.shutdown();
    }
}

/// Tracing output format options
#[derive(Debug, Clone, clap::ValueEnum)]
pub enum TracingFormat {
    /// Pretty-printed human-readable format
    Pretty,
    /// Compact single-line format
    Compact,
    /// Structured JSON format
    Json,
    /// Development format with extra context
    Dev,
}

/// Log level options for CLI
#[derive(Debug, Clone, clap::ValueEnum)]
pub enum LogLevel {
    /// Show all logs (trace level)
    Trace,
    /// Show debug and above
    Debug,
    /// Show info and above
    Info,
    /// Show warnings and above (default)
    Warn,
    /// Show errors only
    Error,
}

impl From<LogLevel> for Level {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Trace => Self::TRACE,
            LogLevel::Debug => Self::DEBUG,
            LogLevel::Info => Self::INFO,
            LogLevel::Warn => Self::WARN,
            LogLevel::Error => Self::ERROR,
        }
    }
}

impl std::str::FromStr for TracingFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "pretty" => Ok(Self::Pretty),
            "compact" => Ok(Self::Compact),
            "json" => Ok(Self::Json),
            "dev" => Ok(Self::Dev),
            _ => Err(format!("Unknown tracing format: {s}")),
        }
    }
}

/// Tracing configuration options.
///
/// Controls format, log level, and optional features like correlation IDs
/// and file location tracking.
#[derive(Debug, Clone)]
pub struct TracingConfig {
    /// Output format for log messages.
    pub format: TracingFormat,
    /// Minimum log level to capture.
    pub level: Level,
    /// Whether to include correlation IDs in log output.
    pub enable_correlation_ids: bool,
    /// Whether to include timestamps in log output.
    pub enable_timestamps: bool,
    /// Whether to include file/line location in log output.
    pub enable_file_location: bool,
    /// Optional custom filter string (overrides level-based filtering).
    pub filter: Option<String>,
}

impl Default for TracingConfig {
    fn default() -> Self {
        Self {
            format: TracingFormat::Pretty,
            level: Level::WARN, // Default to quiet operation
            enable_correlation_ids: true,
            enable_timestamps: true,
            enable_file_location: true,
            filter: None,
        }
    }
}

/// Global correlation ID for tracing request correlation
static CORRELATION_ID: std::sync::OnceLock<Uuid> = std::sync::OnceLock::new();

/// Get or create a correlation ID for the current session.
///
/// Returns the same UUID for all calls within a single process execution.
#[must_use]
pub fn correlation_id() -> Uuid {
    *CORRELATION_ID.get_or_init(Uuid::new_v4)
}

/// Crates besides `cuenv` whose logs follow the chosen level.
const LEVELLED_CRATES: [&str; 4] = [
    "cuenv_cli",
    "cuenv_core",
    "cuengine",
    "cuenv_infrastructure",
];

const fn level_name(level: Level) -> &'static str {
    match level {
        Level::TRACE => "trace",
        Level::DEBUG => "debug",
        Level::INFO => "info",
        Level::WARN => "warn",
        Level::ERROR => "error",
    }
}

/// The filter used when neither a custom filter nor `RUST_LOG` is given:
/// the `cuenv` crate at `cuenv_level`, [`LEVELLED_CRATES`] at `level`.
fn default_filter(cuenv_level: Level, level: Level) -> String {
    let level = level_name(level);
    std::iter::once(format!("cuenv={}", level_name(cuenv_level)))
        .chain(LEVELLED_CRATES.iter().map(|name| format!("{name}={level}")))
        .collect::<Vec<_>>()
        .join(",")
}

/// Initialize tracing with the given configuration.
///
/// Sets up the tracing subscriber with the specified format, level, and filters.
///
/// # Errors
///
/// Returns an error if the tracing filter configuration is invalid.
pub fn init_tracing(config: TracingConfig) -> miette::Result<()> {
    let correlation_id = correlation_id();

    // Create base filter
    let env_filter = if let Some(filter) = config.filter {
        EnvFilter::try_new(filter)
    } else {
        EnvFilter::try_from_default_env()
            .or_else(|_| EnvFilter::try_new(default_filter(config.level, config.level)))
    }
    .map_err(|e| miette::miette!("Failed to create tracing filter: {e}"))?;

    let registry = tracing_subscriber::registry().with(env_filter);

    match config.format {
        TracingFormat::Pretty => {
            let layer = tracing_subscriber::fmt::layer()
                .pretty()
                .with_writer(RedactingStderr::new(LogFormat::Text))
                .with_target(true)
                .with_thread_ids(true)
                .with_thread_names(true);

            registry.with(layer).init();
        }
        TracingFormat::Compact => {
            let layer = tracing_subscriber::fmt::layer()
                .compact()
                .with_writer(RedactingStderr::new(LogFormat::Text))
                .with_target(false)
                .with_thread_ids(false);

            registry.with(layer).init();
        }
        TracingFormat::Json => {
            let layer = tracing_subscriber::fmt::layer()
                .json()
                .with_writer(RedactingStderr::new(LogFormat::JsonLines))
                .with_current_span(true)
                .with_span_list(true);

            registry.with(layer).init();
        }
        TracingFormat::Dev => {
            let layer = tracing_subscriber::fmt::layer()
                .with_writer(RedactingStderr::new(LogFormat::Text))
                .with_file(config.enable_file_location)
                .with_line_number(config.enable_file_location)
                .with_target(true)
                .with_thread_ids(true)
                .with_thread_names(true)
                .with_level(true);

            registry.with(layer).init();
        }
    }

    tracing::info!(
        correlation_id = %correlation_id,
        version = env!("CARGO_PKG_VERSION"),
        format = ?config.format,
        "Tracing initialized for cuenv CLI"
    );

    Ok(())
}

type BoxedLayer = Box<dyn Layer<Registry> + Send + Sync>;

/// The exporter, kept until the command ends so its queue can be flushed.
static TELEMETRY: Mutex<Option<crate::otel::Telemetry>> = Mutex::new(None);

/// Send the spans still queued for the collector and stop exporting. A no-op
/// when export is off. Call it once the command is over.
pub fn shutdown_telemetry() {
    let active = TELEMETRY.lock().ok().and_then(|mut active| active.take());
    if let Some(telemetry) = active {
        telemetry.shutdown();
    }
}

/// How the log layer of the event-based setup is shown.
struct EventLogOptions<'format> {
    format: &'format TracingFormat,
    is_verbose: bool,
    file_location: bool,
}

/// The log layer of the event-based setup, if its format shows logs at this
/// verbosity: JSON always, the others when debugging.
fn event_log_layer(options: &EventLogOptions<'_>) -> Option<BoxedLayer> {
    let EventLogOptions {
        format,
        is_verbose,
        file_location,
    } = *options;
    match format {
        TracingFormat::Json => Some(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(RedactingStderr::new(LogFormat::JsonLines))
                .with_current_span(true)
                .with_span_list(true)
                .boxed(),
        ),
        TracingFormat::Pretty if is_verbose => Some(
            tracing_subscriber::fmt::layer()
                .pretty()
                .with_writer(RedactingStderr::new(LogFormat::Text))
                .with_target(true)
                .with_thread_ids(true)
                .with_thread_names(true)
                .boxed(),
        ),
        TracingFormat::Compact if is_verbose => Some(
            tracing_subscriber::fmt::layer()
                .compact()
                .with_writer(RedactingStderr::new(LogFormat::Text))
                .with_target(false)
                .with_thread_ids(false)
                .boxed(),
        ),
        TracingFormat::Dev if is_verbose => Some(
            tracing_subscriber::fmt::layer()
                .with_writer(RedactingStderr::new(LogFormat::Text))
                .with_file(file_location)
                .with_line_number(file_location)
                .with_target(true)
                .with_thread_ids(true)
                .with_thread_names(true)
                .with_level(true)
                .boxed(),
        ),
        _ => None,
    }
}

/// Initialize tracing with event capture support.
///
/// Returns an `EventReceiver` for the main renderer (CLI, JSON, etc.).
/// The global `EventBus` is stored internally and can be subscribed to
/// via `subscribe_global_events()` for additional subscribers (like TUI).
///
/// # Errors
///
/// Returns an error if the tracing filter is invalid or the event bus is
/// already initialized.
pub fn init_tracing_with_events(config: TracingConfig) -> miette::Result<EventReceiver> {
    let TracingConfig {
        format,
        level,
        enable_file_location,
        filter,
        ..
    } = config;

    // Sync correlation ID with cuenv_events
    let corr_id = correlation_id();
    cuenv_events::set_correlation_id(corr_id);

    // Create event bus and layer
    let event_bus = EventBus::new();
    let sender = event_bus
        .sender()
        .ok_or_else(|| miette::miette!("EventBus sender unavailable"))?;
    // Install the process-wide sender for direct-emit callers (the new
    // `emit!` macros + `cuenv_events::emit`). The CuenvEventLayer
    // installed below remains as a transitional bridge for any code path
    // that still uses `tracing::info!(target: "cuenv::...", ...)`
    // directly without going through the macros.
    let _ = cuenv_events::set_global_sender(sender.clone());
    let event_layer = CuenvEventLayer::new(sender.into_inner());

    // Get a receiver for the main renderer before storing the bus globally
    let main_receiver = event_bus.subscribe();

    // Store the bus globally for additional subscribers (like TUI)
    if GLOBAL_EVENT_BUS.set(event_bus).is_err() {
        return Err(miette::miette!("Global event bus already initialized"));
    }

    // Always capture cuenv events at info level for the event system.
    let user_filter = || {
        if let Some(custom) = &filter {
            EnvFilter::try_new(custom)
        } else {
            EnvFilter::try_from_default_env()
                .or_else(|_| EnvFilter::try_new(default_filter(Level::INFO, level)))
        }
        .map_err(|e| miette::miette!("Failed to create tracing filter: {e}"))
    };

    // The text/JSON log layer, only where logs are wanted on stderr: JSON
    // always, the others when debugging.
    let is_verbose = level == Level::DEBUG || level == Level::TRACE;
    let log_layer = event_log_layer(&EventLogOptions {
        format: &format,
        is_verbose,
        file_location: enable_file_location,
    });

    if let Some(telemetry) = crate::otel::Telemetry::from_environment() {
        // Each layer filters for itself: logs follow the chosen level while
        // the exporter sees every cuenv span, so an exported trace is the
        // same whatever the log level is.
        let mut layers: Vec<BoxedLayer> = vec![event_layer.with_filter(user_filter()?).boxed()];
        if let Some(log_layer) = log_layer {
            layers.push(log_layer.with_filter(user_filter()?).boxed());
        }
        layers.push(telemetry.layer().boxed());
        tracing_subscriber::registry().with(layers).init();
        if let Ok(mut active) = TELEMETRY.lock() {
            *active = Some(telemetry);
        }
    } else {
        // One global filter, as before: a filter layer's verdict applies to
        // every layer whatever its place in the stack.
        tracing_subscriber::registry()
            .with(log_layer)
            .with(user_filter()?)
            .with(event_layer)
            .init();
    }

    tracing::debug!(
        correlation_id = %corr_id,
        version = env!("CARGO_PKG_VERSION"),
        "Event-based tracing initialized"
    );

    Ok(main_receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_parsing() {
        assert!(matches!(
            "pretty".parse::<TracingFormat>().unwrap(),
            TracingFormat::Pretty
        ));
        assert!(matches!(
            "json".parse::<TracingFormat>().unwrap(),
            TracingFormat::Json
        ));
        assert!("invalid".parse::<TracingFormat>().is_err());
    }

    #[test]
    fn test_format_parsing_all_variants() {
        assert!(matches!(
            "compact".parse::<TracingFormat>().unwrap(),
            TracingFormat::Compact
        ));
        assert!(matches!(
            "dev".parse::<TracingFormat>().unwrap(),
            TracingFormat::Dev
        ));
    }

    #[test]
    fn test_format_parsing_case_insensitive() {
        assert!(matches!(
            "PRETTY".parse::<TracingFormat>().unwrap(),
            TracingFormat::Pretty
        ));
        assert!(matches!(
            "JSON".parse::<TracingFormat>().unwrap(),
            TracingFormat::Json
        ));
        assert!(matches!(
            "Compact".parse::<TracingFormat>().unwrap(),
            TracingFormat::Compact
        ));
    }

    #[test]
    fn test_log_level_conversion() {
        assert_eq!(Level::from(LogLevel::Trace), Level::TRACE);
        assert_eq!(Level::from(LogLevel::Debug), Level::DEBUG);
        assert_eq!(Level::from(LogLevel::Info), Level::INFO);
        assert_eq!(Level::from(LogLevel::Warn), Level::WARN);
        assert_eq!(Level::from(LogLevel::Error), Level::ERROR);
    }

    #[test]
    fn default_filter_covers_the_infrastructure_crate() {
        let filter = default_filter(Level::INFO, Level::WARN);
        assert_eq!(
            filter,
            "cuenv=info,cuenv_cli=warn,cuenv_core=warn,cuengine=warn,cuenv_infrastructure=warn"
        );
        assert!(EnvFilter::try_new(&filter).is_ok());
    }

    #[test]
    fn test_tracing_config_default() {
        let config = TracingConfig::default();
        assert!(matches!(config.format, TracingFormat::Pretty));
        assert_eq!(config.level, Level::WARN);
        assert!(config.enable_correlation_ids);
        assert!(config.enable_timestamps);
        assert!(config.enable_file_location);
        assert!(config.filter.is_none());
    }

    #[test]
    fn test_tracing_config_clone() {
        let config = TracingConfig::default();
        let cloned = config.clone();
        assert_eq!(config.level, cloned.level);
        assert_eq!(config.enable_timestamps, cloned.enable_timestamps);
    }

    #[test]
    fn test_tracing_config_debug() {
        let config = TracingConfig::default();
        let debug = format!("{:?}", config);
        assert!(debug.contains("TracingConfig"));
    }

    #[test]
    fn test_tracing_format_debug() {
        let format = TracingFormat::Pretty;
        let debug = format!("{:?}", format);
        assert!(debug.contains("Pretty"));
    }

    #[test]
    fn test_tracing_format_clone() {
        let format = TracingFormat::Json;
        let cloned = format.clone();
        assert!(matches!(cloned, TracingFormat::Json));
    }

    #[test]
    fn test_log_level_debug() {
        let level = LogLevel::Info;
        let debug = format!("{:?}", level);
        assert!(debug.contains("Info"));
    }

    #[test]
    fn test_log_level_clone() {
        let level = LogLevel::Error;
        let cloned = level.clone();
        assert!(matches!(cloned, LogLevel::Error));
    }

    #[test]
    fn test_correlation_id_consistency() {
        let id1 = correlation_id();
        let id2 = correlation_id();
        assert_eq!(id1, id2);
    }

    #[test]
    fn test_subscribe_global_events_before_init() {
        // Before init, subscribe should return None
        // Note: This test may not work if the global is already set by other tests
        // In a fresh run, this should return None
        let result = subscribe_global_events();
        // Result depends on whether other tests have run first
        // We just verify it doesn't panic
        let _ = result;
    }
}
