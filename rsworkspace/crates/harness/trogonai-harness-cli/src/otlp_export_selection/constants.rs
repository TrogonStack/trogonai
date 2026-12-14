//! Constants for the `otlp_export_selection` module.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use trogonai_harness_agent::turn_telemetry::SessionTelemetry;
use trogonai_harness_host_native::EmbeddedComponent;
use trogonai_harness_host_native::otlp_export::OtlpExport;
use trogonai_harness_types::SessionId;

pub(super) static SELECTED: OnceLock<Option<Arc<OtlpExport>>> = OnceLock::new();

/// The session the cached telemetry belongs to: each turn of one session
/// links to the one before, so the telemetry outlives the per-turn context.
pub(super) static SESSION: Mutex<Option<(Option<SessionId>, Arc<SessionTelemetry>)>> = Mutex::new(None);

/// The OTLP exporter this binary carries, when it was built with one.
#[cfg(trogonai_embedded_otlp_exporter)]
#[allow(
    unsafe_code,
    reason = "a release vouches for the precompiled code it embeds; see `embedded_component!`"
)]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = Some(embedded_component!(
    "trogonai-otlp-exporter",
    include_bytes!(env!("TROGONAI_EMBEDDED_OTLP_EXPORTER")),
    "trogonai-otlp-exporter"
));

/// The OTLP exporter this binary carries, when it was built with one.
#[cfg(not(trogonai_embedded_otlp_exporter))]
pub(super) const EMBEDDED: Option<EmbeddedComponent<'static>> = None;
