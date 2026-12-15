//! Whether, and where, this process exports its telemetry.
//!
//! The environment is read by
//! [`trogonai_harness_host_native::otlp_environment`], which every binary that
//! runs the agent shares; see it for the variables. A release build carries
//! the exporter component (see `build.rs`), and
//! `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` names another and always wins.
//! Telemetry never stops the agent: a configuration this cannot honour is
//! reported once on standard error and exporting stays off.

mod constants;

use std::num::NonZeroU64;
use std::sync::Arc;

#[cfg(trogonai_embedded_otlp_exporter)]
use constants::EMBEDDED;
#[cfg(not(trogonai_embedded_otlp_exporter))]
use constants::EMBEDDED;
use constants::{SELECTED, SESSION};
use trogonai_harness_agent::turn_telemetry::{SessionTelemetry, TurnTelemetry};
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{Clock, Entropy};
use trogonai_harness_host_native::otlp_environment;
use trogonai_harness_types::SessionId;

/// Starts exporting when `environment` asks for it.
///
/// # Errors
///
/// The message to print when `TROGONAI_AGENT_OTLP_EXPORTER_COMPONENT` names
/// a file that cannot be read: a component someone named explicitly is not
/// one to skip quietly.
///
/// What each send comes to is written to the tracer `tracer` builds, for
/// `TROGONAI_AGENT_TRACE` to show. It is built only when exporting is on:
/// building one may create the profile's trace file, and nothing may be
/// written before the launch has validated the profile.
pub(crate) fn select(
    environment: &dyn Environment,
    entropy: &dyn Entropy,
    tracer: impl FnOnce() -> Arc<trogonai_harness_host::Tracer>,
) -> Result<(), String> {
    let export = otlp_environment::start_or_warn(
        environment,
        entropy,
        env!("CARGO_PKG_VERSION"),
        EMBEDDED,
        tracer,
        |error| {
            let _ = crate::surface::run::write_real_stderr(&format!("trogonai-agent: telemetry is off: {error}\n"));
        },
    )
    .map_err(|error| error.to_string())?;
    let _ = SELECTED.set(export);
    Ok(())
}

/// The telemetry for turn `turn` of `session`, when this process exports.
///
/// Turns of one session share one [`SessionTelemetry`], so each links to the
/// one before; a different session starts afresh.
pub(crate) fn turn_telemetry(
    session: Option<SessionId>,
    turn: u64,
    clock: &Arc<dyn Clock>,
    entropy: &Arc<dyn Entropy>,
) -> Option<TurnTelemetry> {
    let export = SELECTED.get()?.as_ref()?;
    let turn = NonZeroU64::new(turn)?;
    let mut cached = SESSION.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let reusable = cached
        .as_ref()
        .filter(|(cached_session, _)| *cached_session == session)
        .map(|(_, telemetry)| Arc::clone(telemetry));
    let telemetry = reusable.unwrap_or_else(|| {
        let sink: Arc<dyn trogonai_harness_telemetry::TelemetrySink> = Arc::clone(export) as _;
        let mut fresh = SessionTelemetry::new(sink, Arc::clone(entropy), Arc::clone(clock));
        if let Some(session) = &session {
            fresh = fresh.for_session(session.clone());
        }
        let fresh = Arc::new(fresh);
        *cached = Some((session, Arc::clone(&fresh)));
        fresh
    });
    Some(telemetry.turn(turn, None))
}

/// The telemetry a subagent started under `parent` reports through, when
/// this process exports: a session of the child's own, under the parent's
/// tool call.
pub(crate) fn child_telemetry(
    parent: trogonai_harness_telemetry::SpanContext,
    child: Option<SessionId>,
    clock: &Arc<dyn Clock>,
    entropy: &Arc<dyn Entropy>,
) -> Option<trogonai_harness_agent::turn_telemetry::ChildTelemetry> {
    Some(trogonai_harness_agent::turn_telemetry::ChildTelemetry::new(
        sink()?,
        Arc::clone(entropy),
        Arc::clone(clock),
        child,
        parent,
    ))
}

/// The sink an ACP server reports its turns through, when this process exports.
pub(crate) fn sink() -> Option<Arc<dyn trogonai_harness_telemetry::TelemetrySink>> {
    let export = SELECTED.get()?.as_ref()?;
    Some(Arc::clone(export) as Arc<dyn trogonai_harness_telemetry::TelemetrySink>)
}

/// Sends what is buffered and closes the open turns, waiting at most
/// [`otlp_environment::EXIT_FLUSH`].
///
/// When any of the process's telemetry did not arrive, one line on standard
/// error says so: whoever turned exporting on would otherwise find a gap in
/// their dashboards with nothing to explain it.
pub fn shutdown() {
    if let Some(Some(export)) = SELECTED.get()
        && let Some(trouble) = export.shutdown(otlp_environment::EXIT_FLUSH).trouble()
    {
        let _ = crate::surface::run::write_real_stderr(&format!("trogonai-agent: telemetry: {trouble}\n"));
    }
}

#[cfg(test)]
mod tests;
