//! OpenTelemetry trace export.
//!
//! Off unless the standard OpenTelemetry environment asks for it: nothing is
//! built, no thread starts and no span is enabled, so a run that does not use
//! it pays only the disabled-callsite check `tracing` always does.
//!
//! It is on when `OTEL_EXPORTER_OTLP_ENDPOINT` or
//! `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is set to a non-empty value, unless
//! `OTEL_SDK_DISABLED=true` or `OTEL_TRACES_EXPORTER=none`. Spans leave as
//! OTLP over HTTP with protobuf bodies; the exporter itself reads
//! `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TIMEOUT` and the
//! per-signal variants, and the resource reads `OTEL_SERVICE_NAME` and
//! `OTEL_RESOURCE_ATTRIBUTES`. `OTEL_EXPORTER_OTLP_PROTOCOL` other than
//! `http/protobuf` is refused with a message rather than ignored.
//!
//! Only spans leave the process, never log events, and spans carry names,
//! counts, durations and resource addresses, never configuration values or
//! secrets. Export bypasses the redaction the log writers apply, so a span
//! field must be safe to send to a collector.

use std::time::Duration;

use async_trait::async_trait;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{SpanExporter, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::{Layer, Registry};

/// Longest wait for a collector when `OTEL_EXPORTER_OTLP_TIMEOUT` is unset
/// and at shutdown. The run is already over when the last spans are sent, so
/// a slow collector must not hold the command for long.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// The exporter's HTTP transport: the workspace's `reqwest`, blocking, because
/// the batch processor exports from its own thread, not from a runtime.
#[derive(Debug)]
struct BlockingClient(reqwest::blocking::Client);

#[async_trait]
impl HttpClient for BlockingClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let request = reqwest::blocking::Request::try_from(request)?;
        let response = self.0.execute(request)?;
        let mut converted = Response::builder().status(response.status());
        if let Some(headers) = converted.headers_mut() {
            headers.extend(response.headers().clone());
        }
        Ok(converted.body(response.bytes()?)?)
    }
}

/// A running exporter. Dropping it without [`Telemetry::shutdown`] loses the
/// spans not yet sent.
#[derive(Debug)]
pub struct Telemetry {
    provider: SdkTracerProvider,
}

fn non_empty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Whether the environment, read through `variable`, asks for trace export.
fn requested(variable: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| variable(name).filter(|value| !value.is_empty());
    let endpoint = set("OTEL_EXPORTER_OTLP_ENDPOINT").is_some()
        || set("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT").is_some();
    let is = |name: &str, wanted: &str| {
        set(name).is_some_and(|value| value.eq_ignore_ascii_case(wanted))
    };
    endpoint && !is("OTEL_SDK_DISABLED", "true") && !is("OTEL_TRACES_EXPORTER", "none")
}

impl Telemetry {
    /// Start exporting when the environment asks for it.
    ///
    /// A collector that cannot be configured is reported on stderr and the
    /// run goes on without telemetry: observability must never fail a
    /// command.
    #[must_use]
    pub fn from_environment() -> Option<Self> {
        if !requested(|name| std::env::var(name).ok()) {
            return None;
        }
        match Self::build() {
            Ok(telemetry) => Some(telemetry),
            Err(reason) => {
                // The subscriber is not installed yet, so the event macros
                // have nowhere to go.
                #[allow(clippy::print_stderr)]
                {
                    eprintln!("warning: OpenTelemetry export is disabled: {reason}");
                }
                None
            }
        }
    }

    fn build() -> Result<Self, String> {
        for name in [
            "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
            "OTEL_EXPORTER_OTLP_PROTOCOL",
        ] {
            if let Some(protocol) = non_empty(name)
                && protocol != "http/protobuf"
            {
                return Err(format!(
                    "{name}={protocol} is not supported; cuenv exports OTLP as http/protobuf"
                ));
            }
        }
        let timeout = non_empty("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT")
            .or_else(|| non_empty("OTEL_EXPORTER_OTLP_TIMEOUT"))
            .and_then(|millis| millis.parse::<u64>().ok())
            .map_or(SHUTDOWN_TIMEOUT, Duration::from_millis);
        let client = std::thread::Builder::new()
            .name("otel-http-client".into())
            .spawn(move || {
                reqwest::blocking::Client::builder()
                    .timeout(timeout)
                    .build()
            })
            .map_err(|error| error.to_string())?
            .join()
            .map_err(|_| "building the HTTP client panicked".to_string())?
            .map_err(|error| error.to_string())?;
        let exporter = SpanExporter::builder()
            .with_http()
            .with_http_client(BlockingClient(client))
            .build()
            .map_err(|error| error.to_string())?;
        let mut resource = Resource::builder();
        if non_empty("OTEL_SERVICE_NAME").is_none() {
            resource = resource.with_service_name("cuenv");
        }
        let resource = resource
            .with_attribute(opentelemetry::KeyValue::new(
                "service.version",
                env!("CARGO_PKG_VERSION"),
            ))
            .build();
        let provider = SdkTracerProvider::builder()
            .with_resource(resource)
            .with_batch_exporter(exporter)
            .build();
        Ok(Self { provider })
    }

    /// The `tracing` layer that turns spans into OpenTelemetry spans.
    ///
    /// It sees `cuenv` spans of info level and above, and no events.
    #[must_use]
    pub fn layer(&self) -> impl Layer<Registry> + Send + Sync + use<> {
        let tracer: SdkTracer = self.provider.tracer("cuenv");
        tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_location(false)
            .with_threads(false)
            .with_filter(filter_fn(|metadata| {
                metadata.is_span()
                    && metadata.target().starts_with("cuenv")
                    && *metadata.level() <= tracing::Level::INFO
            }))
    }

    /// Send what is still queued and stop. Call it before the process ends,
    /// and while no span is open.
    pub fn shutdown(self) {
        // A collector that is down must not turn a finished command into a
        // failure or hold it for long: the error is dropped.
        let _ = self.provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn nothing_is_exported_without_an_endpoint() {
        assert!(!requested(environment(&[])));
        assert!(!requested(environment(&[(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            ""
        )])));
    }

    #[test]
    fn an_endpoint_turns_export_on() {
        assert!(requested(environment(&[(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "http://localhost:4318"
        )])));
        assert!(requested(environment(&[(
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            "http://localhost:4318/v1/traces"
        )])));
    }

    #[test]
    fn the_standard_switches_turn_it_off() {
        for switch in [
            ("OTEL_SDK_DISABLED", "true"),
            ("OTEL_TRACES_EXPORTER", "none"),
        ] {
            let pairs = [
                ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
                switch,
            ];
            assert!(!requested(environment(&pairs)), "{switch:?}");
        }
    }
}
