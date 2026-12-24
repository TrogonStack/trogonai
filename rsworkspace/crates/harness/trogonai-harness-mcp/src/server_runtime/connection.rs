//! What bounds one attempt to reach a server.
//!
//! Reaching a server can stop for three unrelated reasons: whoever asked gave
//! up, the runtime the connection belongs to is being retired, or the attempt
//! ran out of time. They are kept apart because they are different things to
//! report, and because only one of them is the runtime's own doing.

use std::sync::atomic::AtomicBool;

use trogonai_harness_host::Clock;

use crate::contract::{DEFAULT_ELICITATION_TIMEOUT_MS, DEFAULT_OPERATION_TIMEOUT_MS};
use crate::operation_control::{CancellationSources, OperationHaltedError};
use crate::server_runtime::server::McpServer;
use crate::stdio::elapsed_millis;

/// Which of the two deadlines an attempt is measured against.
///
/// They are named here because a connection that is being opened and a call on a connection
/// that is already open are given different amounts of time, and which one applies is not
/// something a reader should have to infer from `true`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ConnectionTimeout {
    /// The time a call on an open connection is given.
    #[default]
    Operation,
    /// The longer time opening a connection is given.
    Startup,
}

/// Everything that can stop one attempt to reach a server.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConnectionControl<'connection> {
    /// The moment past which the attempt is out of time, when it has one.
    pub deadline_ms: Option<i64>,
    /// The caller's give-up flag.
    pub cancel_flag: Option<&'connection AtomicBool>,
    /// The runtime's retirement flag.
    pub lifecycle_cancel_flag: Option<&'connection AtomicBool>,
    /// Which deadline applies when one has to be worked out.
    pub timeout: ConnectionTimeout,
}

impl<'connection> ConnectionControl<'connection> {
    /// The two give-up flags, read together.
    pub const fn cancellation(&self) -> CancellationSources<'connection> {
        CancellationSources {
            caller: self.cancel_flag,
            runtime: self.lifecycle_cancel_flag,
        }
    }

    /// Gives the attempt a startup deadline unless one is already set.
    ///
    /// Existing deadlines belong to the whole connection operation, including
    /// fallback, so a later restart cannot extend what was already started.
    #[must_use]
    pub fn start_at(self, now_ms: i64, configured_timeout_ms: u32) -> Self {
        if self.deadline_ms.is_some() {
            return self;
        }
        Self {
            deadline_ms: Some(startup_deadline_at(now_ms, configured_timeout_ms, None)),
            ..self
        }
    }

    /// Reserves half of the remaining startup budget for initialization when an
    /// older stdio server ignores discovery instead of returning method-not-found.
    #[must_use]
    pub fn discovery_probe_at(self, now_ms: i64) -> Self {
        let Some(end_ms) = self.deadline_ms else {
            return self;
        };
        let remaining = end_ms.saturating_sub(now_ms);
        if remaining <= 0 {
            return self;
        }
        Self {
            deadline_ms: Some(now_ms + remaining / 2),
            ..self
        }
    }
}

/// How long opening a connection is given, honoring a private override when one
/// is present.
#[must_use]
pub fn startup_timeout_ms(configured_timeout_ms: u32, override_ms: Option<u32>) -> u32 {
    match override_ms {
        Some(timeout_ms) => timeout_ms,
        None => configured_timeout_ms,
    }
}

/// The moment a connection that is being opened runs out of time at `now_ms`.
#[must_use]
pub fn startup_deadline_at(now_ms: i64, configured_timeout_ms: u32, override_ms: Option<u32>) -> i64 {
    now_ms.saturating_add(i64::from(startup_timeout_ms(configured_timeout_ms, override_ms)))
}

/// The moment a connection that is being opened runs out of time.
///
/// Here the whole crate keeps deadlines as awake milliseconds, so the conversion is the
/// identity and only the addition can run off the end.
#[must_use]
pub fn startup_deadline_ms(clock: &dyn Clock, configured_timeout_ms: u32) -> i64 {
    startup_deadline_at(elapsed_millis(clock), configured_timeout_ms, None)
}

/// The bounds one attempt gets, with a startup deadline worked out if it needs
/// one.
///
/// An attempt that is already measured against an operation deadline is handed
/// back untouched. One that is opening a connection is given the longer budget
/// here and then, having been given it, is an ordinary bounded attempt: the
/// deadline is worked out once rather than once per retry.
#[must_use]
pub fn connection_attempt_control<'connection>(
    control: ConnectionControl<'connection>,
    configured_timeout_ms: u32,
    clock: &dyn Clock,
) -> ConnectionControl<'connection> {
    match control.timeout {
        ConnectionTimeout::Operation => control,
        ConnectionTimeout::Startup => ConnectionControl {
            deadline_ms: Some(startup_deadline_ms(clock, configured_timeout_ms)),
            timeout: ConnectionTimeout::Operation,
            ..control
        },
    }
}

/// Whether an attempt bounded by `control` may still continue at `now_ms`.
///
/// Cancellation is read first, so an attempt somebody gave up on is reported as
/// cancelled even when its deadline had also passed. An attempt with no
/// deadline can only be stopped by one of the flags.
pub fn check_connection_control(control: &ConnectionControl<'_>, now_ms: i64) -> Result<(), OperationHaltedError> {
    let state = control.cancellation().state();
    if state.cancelled() {
        return Err(OperationHaltedError::Cancelled(state));
    }
    match control.deadline_ms {
        Some(deadline_ms) if now_ms >= deadline_ms => Err(OperationHaltedError::TimedOut),
        _ => Ok(()),
    }
}

/// The moment one request on this server runs out of time.
#[must_use]
pub fn operation_deadline_ms(server: &McpServer, clock: &dyn Clock) -> i64 {
    elapsed_millis(clock).saturating_add(i64::from(server.config.operation_timeout_ms))
}

/// The moment a question put to whoever is driving the runtime runs out of time.
///
/// A person answering a prompt is given the same long budget whatever server
/// asked, because the time is theirs rather than the server's.
#[must_use]
pub fn elicitation_deadline_ms(clock: &dyn Clock) -> i64 {
    elapsed_millis(clock).saturating_add(i64::from(DEFAULT_ELICITATION_TIMEOUT_MS))
}

/// The moment starting a subscription runs out of time.
///
/// Starting a subscription happens inside some larger request, so it gets the
/// startup budget or whatever is left of the request's, whichever runs out
/// first. A subscription started outside any request has only its own budget.
#[must_use]
pub fn subscription_startup_deadline_ms(
    server: &McpServer,
    clock: &dyn Clock,
    operation_deadline_ms: Option<i64>,
) -> i64 {
    let startup = startup_deadline_ms(clock, server.config.startup_timeout_ms);
    operation_deadline_ms.map_or(startup, |operation| operation.min(startup))
}

/// The moment a request that touches every server runs out of time.
///
/// Listing or searching tools reaches every enabled server at once, so it can
/// only be given the time the least patient of them would allow: a server
/// configured to give up after two seconds is not made to wait ten because
/// another one would have. With no enabled server to ask, the contract default
/// stands.
///
/// There is no fourth, so what is left here is whether the server is enabled.
#[must_use]
pub fn catalog_operation_deadline_ms<'servers>(
    servers: impl IntoIterator<Item = &'servers McpServer>,
    started_ms: i64,
) -> i64 {
    let timeout_ms = servers
        .into_iter()
        .filter(|server| server.config.enabled)
        .map(|server| server.config.operation_timeout_ms)
        .min()
        .unwrap_or(DEFAULT_OPERATION_TIMEOUT_MS);
    started_ms.saturating_add(i64::from(timeout_ms))
}

#[cfg(test)]
mod tests;
