#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Reports what the agent is doing to the Herdr terminal multiplexer.
//!
//! A `status-hook` component: it owns Herdr's request format and reaches
//! Herdr only through the host's `multiplexer` channel, which the host binds
//! to the one pane the agent runs in. With no multiplexer bound, every report
//! is dropped and no hook ever fails because of it.

mod constants;
pub mod protocol;

use protocol::{Request, State, announce, release};

/// A lifecycle event, reduced to what Herdr needs from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'text> {
    /// A session became live; `resumable` when it is on disk.
    SessionStart {
        /// The session, when the scope names one.
        session: Option<&'text str>,
        /// Whether reopening it by id would find it.
        resumable: bool,
    },
    /// A turn began.
    TurnStart,
    /// A turn is waiting on a person, for the reason the label names.
    Attention(&'static str),
    /// A turn ended.
    TurnEnd,
    /// The live session is ending.
    SessionEnd,
}

/// The requests that tell Herdr about `event`, in the order they must arrive.
///
/// A session report comes after a state report because Herdr only takes a
/// resume command from a reporter that already holds the pane.
#[must_use]
pub fn plan(event: Event<'_>) -> Vec<Request<'_>> {
    let report = |state, status| Request::Report { state, status };
    match event {
        Event::SessionStart { session, resumable } => {
            let mut requests = vec![report(State::Idle, None)];
            requests.extend(announce());
            if resumable && let Some(session) = session.filter(|id| !id.is_empty()) {
                requests.push(Request::Session(session));
            }
            requests
        }
        Event::TurnStart => vec![report(State::Working, None)],
        Event::Attention(label) => vec![report(State::Blocked, Some(label))],
        Event::TurnEnd => vec![report(State::Idle, None)],
        Event::SessionEnd => release().to_vec(),
    }
}

#[allow(unsafe_code)]
#[cfg(target_arch = "wasm32")]
mod bindings;

#[cfg(test)]
mod tests;
