//! Whether, and where, a process exports its telemetry, read from its
//! environment.
//!
//! Every binary that runs the agent reads the same variables, so a person
//! sets up exporting once whichever one they launch.
//!
//! Exporting is off unless `TROGONAI_AGENT_TELEMETRY=1`. The standard
//! OpenTelemetry variables are often set for other tools in the same shell,
//! and an agent that started sending its work to a collector because some
//! other program was configured to would be a surprise. The explicit switch
//! is the consent, and the `OTEL_*` variables are the destination.
//!
//! With the switch on, the OpenTelemetry exporter variables apply as the
//! specification defines them:
//!
//! - `OTEL_EXPORTER_OTLP_ENDPOINT`, a base URL to which `/v1/traces`,
//!   `/v1/metrics` and `/v1/logs` are appended, or
//!   `OTEL_EXPORTER_OTLP_{TRACES,METRICS,LOGS}_ENDPOINT`, used exactly as
//!   given. Logs carry events, such as which instruction files a turn ran
//!   under, as log records with an `event_name`.
//! - `OTEL_TRACES_EXPORTER`, `OTEL_METRICS_EXPORTER` and `OTEL_LOGS_EXPORTER`:
//!   `none` turns a signal off.
//! - `OTEL_EXPORTER_OTLP_PROTOCOL`: only `http/protobuf`, the default.
//! - `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TIMEOUT`,
//!   `OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES` and `OTEL_SDK_DISABLED`.
//!
//! The exporter is the `otlp-exporter` component.
//! `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` names one, and a binary may carry
//! its own for when it does not.

use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{Entropy, Tracer};

use crate::embedded_component::{ComponentCode, EmbeddedComponent};
use crate::otlp_export::{ExporterConfig, OtlpExport, OtlpExportError};

mod constants;
use constants::{AGENT_NAME, DEFAULT_TIMEOUT, ENABLE_VARIABLE, PROTOCOL};
pub use constants::{COMPONENT_VARIABLE, EXIT_FLUSH};

/// Why the environment's telemetry settings were not honoured.
#[derive(Debug, thiserror::Error)]
pub enum SelectionError {
    /// A signal asks for an OTLP protocol other than `http/protobuf`.
    #[error("OTLP protocol `{protocol}` for {signal} is not supported; only `{PROTOCOL}` is")]
    UnsupportedProtocol {
        /// `traces`, `metrics` or `logs`.
        signal: &'static str,
        /// The protocol asked for.
        protocol: String,
    },
    /// `OTEL_EXPORTER_OTLP_TIMEOUT` is not a positive number of milliseconds.
    #[error("OTEL_EXPORTER_OTLP_TIMEOUT `{0}` is not milliseconds")]
    Timeout(String),
    /// A `key=value` list variable has an entry that cannot be read.
    #[error("{variable}: {problem}")]
    Pairs {
        /// The variable.
        variable: &'static str,
        /// What is wrong with it.
        problem: String,
    },
    /// The component `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` names cannot be
    /// read.
    #[error("{COMPONENT_VARIABLE}: {path}: {source}")]
    UnreadableComponent {
        /// The path it names.
        path: String,
        /// Why it could not be read.
        source: std::io::Error,
    },
    /// Exporting is on, but no component was named and the binary carries
    /// none.
    #[error(
        "{ENABLE_VARIABLE} is on, but this build carries no OTLP exporter; \
         set {COMPONENT_VARIABLE} to a built trogonai-otlp-exporter.wasm"
    )]
    NoComponent,
    /// The component would not start.
    #[error(transparent)]
    Start(#[from] OtlpExportError),
}

impl SelectionError {
    /// Whether the process should refuse to start rather than run without
    /// exporting. Only a component someone named and that cannot be read
    /// is: a path given explicitly is not one to skip quietly. Everything
    /// else turns exporting off, because telemetry never stops the agent.
    #[must_use]
    pub const fn stops_launch(&self) -> bool {
        matches!(self, Self::UnreadableComponent { .. })
    }
}

/// Starts exporting when `environment` asks for it.
///
/// `embedded` is the component a binary carries for when
/// `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` names none, and `service_version`
/// is the binary's version, reported as `service.version`.
///
/// What each send comes to is written, under the `telemetry` scope, to the
/// tracer `tracer` builds. It is called only when exporting is on: building a
/// tracer may create a profile's trace file, and a process that exports
/// nothing writes nothing for it.
///
/// # Errors
///
/// A [`SelectionError`]; see [`SelectionError::stops_launch`] for which ones
/// should stop the process.
pub fn start_from_environment(
    environment: &dyn Environment,
    entropy: &dyn Entropy,
    service_version: &str,
    embedded: Option<EmbeddedComponent<'static>>,
    tracer: impl FnOnce() -> Arc<Tracer>,
) -> Result<Option<Arc<OtlpExport>>, SelectionError> {
    let Some(config) = exporter_config(environment, entropy, service_version)? else {
        return Ok(None);
    };
    let code = exporter_component(environment, embedded)?;
    Ok(Some(OtlpExport::start(code, config, tracer())?))
}

/// [`start_from_environment`] under the rule every binary keeps: a setting
/// that cannot be honoured is passed to `warn` and exporting stays off,
/// because telemetry never stops the agent.
///
/// # Errors
///
/// Only a [`SelectionError`] that [`SelectionError::stops_launch`].
pub fn start_or_warn(
    environment: &dyn Environment,
    entropy: &dyn Entropy,
    service_version: &str,
    embedded: Option<EmbeddedComponent<'static>>,
    tracer: impl FnOnce() -> Arc<Tracer>,
    warn: impl FnOnce(&SelectionError),
) -> Result<Option<Arc<OtlpExport>>, SelectionError> {
    match start_from_environment(environment, entropy, service_version, embedded, tracer) {
        Ok(export) => Ok(export),
        Err(error) if error.stops_launch() => Err(error),
        Err(error) => {
            warn(&error);
            Ok(None)
        }
    }
}

/// The component to export with: the one the environment names, else
/// `embedded`.
///
/// # Errors
///
/// [`SelectionError::UnreadableComponent`] when the named file cannot be read,
/// and [`SelectionError::NoComponent`] when there is neither.
fn exporter_component(
    environment: &dyn Environment,
    embedded: Option<EmbeddedComponent<'static>>,
) -> Result<ComponentCode, SelectionError> {
    match environment
        .var(COMPONENT_VARIABLE)
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty())
    {
        Some(path) => std::fs::read(&path)
            .map(ComponentCode::from)
            .map_err(|source| SelectionError::UnreadableComponent { path, source }),
        None => embedded.map(ComponentCode::from).ok_or(SelectionError::NoComponent),
    }
}

/// What the environment asks for, or `None` when it asks for nothing.
///
/// # Errors
///
/// A setting that asks for something the exporter cannot do.
fn exporter_config(
    environment: &dyn Environment,
    entropy: &dyn Entropy,
    service_version: &str,
) -> Result<Option<ExporterConfig>, SelectionError> {
    let var = |name: &str| {
        environment
            .var(name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    if var(ENABLE_VARIABLE).as_deref() != Some("1")
        || var("OTEL_SDK_DISABLED").is_some_and(|value| value.eq_ignore_ascii_case("true"))
    {
        return Ok(None);
    }
    let base = var("OTEL_EXPORTER_OTLP_ENDPOINT");
    let generic_protocol = var("OTEL_EXPORTER_OTLP_PROTOCOL");
    let signal = |name: &'static str, path: &str| -> Result<Option<String>, SelectionError> {
        let upper = name.to_ascii_uppercase();
        let exporter = var(&format!("OTEL_{upper}_EXPORTER")).unwrap_or_else(|| "otlp".to_owned());
        if !exporter.split(',').any(|one| one.trim().eq_ignore_ascii_case("otlp")) {
            return Ok(None);
        }
        let Some(endpoint) = var(&format!("OTEL_EXPORTER_OTLP_{upper}_ENDPOINT")).or_else(|| {
            base.as_ref()
                .map(|base| format!("{}/{path}", base.trim_end_matches('/')))
        }) else {
            // A signal with nowhere to go is off, whatever protocol is named.
            return Ok(None);
        };
        let protocol = var(&format!("OTEL_EXPORTER_OTLP_{upper}_PROTOCOL")).or_else(|| generic_protocol.clone());
        if let Some(protocol) = protocol
            && protocol != PROTOCOL
        {
            return Err(SelectionError::UnsupportedProtocol { signal: name, protocol });
        }
        Ok(Some(endpoint))
    };
    let traces_endpoint = signal("traces", "v1/traces")?;
    let metrics_endpoint = signal("metrics", "v1/metrics")?;
    let logs_endpoint = signal("logs", "v1/logs")?;
    if traces_endpoint.is_none() && metrics_endpoint.is_none() && logs_endpoint.is_none() {
        return Ok(None);
    }
    let timeout = match var("OTEL_EXPORTER_OTLP_TIMEOUT") {
        Some(millis) => millis
            .parse::<u64>()
            .ok()
            .filter(|millis| *millis > 0)
            .map(Duration::from_millis)
            .ok_or(SelectionError::Timeout(millis))?,
        None => DEFAULT_TIMEOUT,
    };
    let headers = var("OTEL_EXPORTER_OTLP_HEADERS")
        .map(|list| pairs(&list, "OTEL_EXPORTER_OTLP_HEADERS"))
        .transpose()?
        .unwrap_or_default();
    let mut resource = var("OTEL_RESOURCE_ATTRIBUTES")
        .map(|list| pairs(&list, "OTEL_RESOURCE_ATTRIBUTES"))
        .transpose()?
        .unwrap_or_default();
    // `OTEL_SERVICE_NAME` wins over a `service.name` in the attribute list,
    // as the specification says.
    if let Some(name) = var("OTEL_SERVICE_NAME") {
        resource.retain(|(key, _)| key != "service.name");
        resource.push(("service.name".to_owned(), name));
    }
    if !resource.iter().any(|(key, _)| key == "service.name") {
        resource.push(("service.name".to_owned(), AGENT_NAME.to_owned()));
    }
    resource.retain(|(key, _)| key != "service.instance.id" && key != "service.version");
    resource.push(("service.version".to_owned(), service_version.to_owned()));
    // Each process is its own instance, so two runs never add into one series.
    let mut instance = [0_u8; 16];
    entropy.fill(&mut instance);
    resource.push((
        "service.instance.id".to_owned(),
        trogonai_harness_types::hex::encode(&instance),
    ));
    Ok(Some(ExporterConfig {
        traces_endpoint,
        metrics_endpoint,
        logs_endpoint,
        headers,
        timeout,
        resource,
        agent_name: AGENT_NAME.to_owned(),
    }))
}

/// Reads `key=value,key=value`, percent-decoding both halves, as the
/// specification's header and resource-attribute variables are written.
fn pairs(list: &str, variable: &'static str) -> Result<Vec<(String, String)>, SelectionError> {
    let problem = |problem: String| SelectionError::Pairs { variable, problem };
    list.split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| problem(format!("entry `{pair}` is not key=value")))?;
            let key = percent_decode(key.trim())
                .filter(|key| !key.is_empty())
                .ok_or_else(|| problem("an unreadable key".to_owned()))?;
            let value =
                percent_decode(value.trim()).ok_or_else(|| problem(format!("an unreadable value for `{key}`")))?;
            Ok((key, value))
        })
        .collect()
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let pair = bytes.get(at + 1..at + 3)?;
            let digits = std::str::from_utf8(pair).ok()?;
            decoded.push(u8::from_str_radix(digits, 16).ok()?);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests;
