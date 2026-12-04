//! The requests Herdr's socket API takes, one JSON object per line.
//!
//! Byte for byte what the native reporter used to send, except that a line
//! carries no trailing newline: the host's `multiplexer` channel adds the
//! framing and refuses any control character inside a line.

use serde::Serialize;

use crate::constants::{AGENT_NAME, RESUME_COMMAND, SOURCE};

/// What the agent is doing, as Herdr models it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for something to do.
    Idle,
    /// Working on a turn.
    Working,
    /// Waiting on a person.
    Blocked,
}

impl State {
    const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
        }
    }
}

/// One request, addressed to a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request<'text> {
    /// What the agent is doing, with an optional short label.
    Report {
        /// The state.
        state: State,
        /// A label shown beside the state, such as what the agent waits on.
        status: Option<&'text str>,
    },
    /// The session the pane runs, and the command that reopens it.
    Session(&'text str),
    /// The pane's label, or `None` to clear it.
    PaneRename(Option<&'text str>),
    /// The agent's name, or `None` to clear it.
    AgentRename(Option<&'text str>),
    /// Gives up this reporter's hold on the pane.
    ClearAuthority,
}

/// What claims a pane for this agent, after the state report that has to come
/// first: Herdr only accepts a session from a reporter that holds the pane.
#[must_use]
pub const fn announce() -> [Request<'static>; 2] {
    [
        Request::PaneRename(Some(AGENT_NAME)),
        Request::AgentRename(Some(AGENT_NAME)),
    ]
}

/// What releases the pane, so it does not go on showing a finished agent.
#[must_use]
pub const fn release() -> [Request<'static>; 3] {
    [
        Request::AgentRename(None),
        Request::ClearAuthority,
        Request::PaneRename(None),
    ]
}

/// The line's envelope: the request id, the method and its parameters.
#[derive(Serialize)]
struct Envelope<'text> {
    id: String,
    method: &'static str,
    params: Params<'text>,
}

/// The parameters of each method.
#[derive(Serialize)]
#[serde(untagged)]
enum Params<'text> {
    Report {
        pane_id: &'text str,
        source: &'static str,
        agent: &'static str,
        state: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        custom_status: Option<&'text str>,
    },
    Session {
        pane_id: &'text str,
        source: &'static str,
        agent: &'static str,
        agent_session_id: &'text str,
        resume_argv: [&'text str; 3],
    },
    PaneRename {
        pane_id: &'text str,
        label: Option<&'text str>,
    },
    AgentRename {
        target: &'text str,
        name: Option<&'text str>,
    },
    ClearAuthority {
        pane_id: &'text str,
        source: &'static str,
    },
}

impl Request<'_> {
    /// The request as the one line that carries it, without a newline.
    #[must_use]
    pub fn line(&self, id: u64, pane: &str) -> String {
        let (method, params) = match *self {
            Self::Report { state, status } => (
                "pane.report_agent",
                Params::Report {
                    pane_id: pane,
                    source: SOURCE,
                    agent: AGENT_NAME,
                    state: state.label(),
                    custom_status: status,
                },
            ),
            Self::Session(session) => (
                "pane.report_agent_session",
                Params::Session {
                    pane_id: pane,
                    source: SOURCE,
                    agent: AGENT_NAME,
                    agent_session_id: session,
                    resume_argv: [RESUME_COMMAND, "--resume", session],
                },
            ),
            Self::PaneRename(label) => ("pane.rename", Params::PaneRename { pane_id: pane, label }),
            Self::AgentRename(name) => ("agent.rename", Params::AgentRename { target: pane, name }),
            Self::ClearAuthority => (
                "pane.clear_agent_authority",
                Params::ClearAuthority {
                    pane_id: pane,
                    source: SOURCE,
                },
            ),
        };
        let envelope = Envelope {
            id: id.to_string(),
            method,
            params,
        };
        serde_json::to_string(&envelope).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
