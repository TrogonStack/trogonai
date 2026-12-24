//! Tracking a legacy-wire URL question the runtime has asked the client about, until
//! the MCP server it was raised against says the person finished with it.
//!
//! A legacy MCP server that needs a person to visit a URL cannot answer the
//! call that asked; it answers later, on whatever connection it has, naming
//! the interaction by an id of its own choosing (`source_id`). The runtime has
//! already asked the client an ACP elicitation about that same interaction,
//! under an id the runtime chose (`acp_id`). This module is the table that lets a
//! completion arriving under `source_id` be turned into the `acp_id` the ACP
//! side is waiting on - the two names never collide because nothing besides
//! this table has to know both of them.
//!
//! `accept` checks all six generations a question was raised under
//! (`runtime`, `connection`, `client`, `catalog`, `request`, `auth`) because
//! it is the ACP side confirming its own question is still the one it asked.
//! `consume` checks only four (`runtime`, `connection`, `client`, `auth`):
//! the server reporting completion never knew the catalog or request
//! generation to begin with, so those two cannot be part of what it claims.

use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use trogonai_harness_host::Clock;

use trogonai_harness_mcp::call_result::{
    InputOrigin, LegacyUrlAcceptTransition, LegacyUrlCompletion, LegacyUrlCompletionSink, LegacyUrlConsumeTransition,
};
use trogonai_harness_mcp::elicitation::{AnswerBinding, Binding, RequestState, Scope, Transition, decide_transition};

use crate::outbound::MAX_PENDING_OUTBOUND;

mod constants;
use constants::{LEGACY_URL_COMPLETION_TIMEOUT_MS, LOCK_POISONED};

/// Sends one JSON-RPC notification to the client.
///
/// A seam so this module does not depend on which `jsonrpc::Writer<S>`, or
/// what locking sending a frame needs; whoever owns the connection adapts it
/// to this one method.
pub trait NotificationSink {
    /// Delivers the notification on the owning client connection.
    fn notify(&self, method: &str, params: &serde_json::Value);
}

/// Milliseconds on the host's monotonic clock.
///
/// [`Clock::elapsed`] has the same property, and unlike `std::time::Instant` it works on the
/// component target, where the host owns every clock.
fn server_awake_millis(clock: &dyn Clock) -> i64 {
    i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// One legacy-wire URL question the runtime is waiting on an answer, then a
/// completion, for.
struct PendingLegacyUrl {
    server_name: String,
    /// The id the MCP server names when it reports this finished.
    source_id: String,
    /// The outbound ACP elicitation id the runtime asked the client under.
    acp_id: String,
    session_id: String,
    tool_call_id: String,
    runtime_generation: u64,
    connection_generation: u64,
    client_generation: u64,
    catalog_generation: u64,
    request_generation: u64,
    auth_generation: u64,
    deadline_ms: i64,
    /// Whether the person has agreed to open the URL.
    accepted: bool,
    /// Whether the server has said the interaction finished.
    completed: bool,
}

impl PendingLegacyUrl {
    fn binding(&self) -> Binding<'_> {
        Binding {
            server_name: &self.server_name,
            scope: Scope::AcpSession {
                session_id: &self.session_id,
                tool_call_id: Some(&self.tool_call_id),
            },
            runtime_generation: self.runtime_generation,
            connection_generation: self.connection_generation,
            client_generation: self.client_generation,
            catalog_generation: self.catalog_generation,
            request_generation: self.request_generation,
            auth_generation: self.auth_generation,
            user_identity: None,
            deadline_ms: self.deadline_ms,
        }
    }

    /// Whether this entry may be pruned before a new one is reserved: its
    /// deadline has passed, or the same server has since moved on to
    /// generations this entry was not asked under.
    fn stale(&self, origin: &InputOrigin<'_>, now_ms: i64) -> bool {
        let stale_generation = self.server_name == origin.server_name
            && (self.runtime_generation != origin.runtime_generation
                || self.connection_generation != origin.connection_generation
                || self.client_generation != origin.client_generation
                || self.auth_generation != origin.auth_generation);
        self.deadline_ms < now_ms || stale_generation
    }
}

/// The pending-legacy-URL table one server connection tracks.
pub struct PendingLegacyUrls {
    entries: Mutex<Vec<PendingLegacyUrl>>,
    clock: Arc<dyn Clock>,
}

impl PendingLegacyUrls {
    /// A table with nothing pending, whose deadlines run on `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            clock,
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means another thread already panicked mid-update"
    )]
    fn lock(&self) -> MutexGuard<'_, Vec<PendingLegacyUrl>> {
        self.entries.lock().expect(LOCK_POISONED)
    }

    /// Opens a new legacy URL question, keyed by both `source_id` (the
    /// server's name for it) and `acp_id` (the ACP elicitation the runtime raised for
    /// it).
    ///
    /// Prunes stale entries first, then refuses if the table is at
    /// [`MAX_PENDING_OUTBOUND`] or if `origin`'s server already has an entry
    /// under `source_id`.
    pub fn reserve(
        &self,
        origin: &InputOrigin<'_>,
        source_id: &str,
        acp_id: &str,
        session_id: &str,
        tool_call_id: &str,
    ) -> bool {
        let mut entries = self.lock();
        let now_ms = server_awake_millis(self.clock.as_ref());
        entries.retain(|pending| !pending.stale(origin, now_ms));

        if entries.len() >= MAX_PENDING_OUTBOUND {
            return false;
        }
        if entries
            .iter()
            .any(|pending| pending.server_name == origin.server_name && pending.source_id == source_id)
        {
            return false;
        }

        entries.push(PendingLegacyUrl {
            server_name: origin.server_name.to_string(),
            source_id: source_id.to_string(),
            acp_id: acp_id.to_string(),
            session_id: session_id.to_string(),
            tool_call_id: tool_call_id.to_string(),
            runtime_generation: origin.runtime_generation,
            connection_generation: origin.connection_generation,
            client_generation: origin.client_generation,
            catalog_generation: origin.catalog_generation,
            request_generation: origin.request_generation,
            auth_generation: origin.auth_generation,
            deadline_ms: now_ms.checked_add(LEGACY_URL_COMPLETION_TIMEOUT_MS).unwrap_or(i64::MAX),
            accepted: false,
            completed: false,
        });
        true
    }

    /// Drops a pending question by its ACP elicitation id, if it is still
    /// there. A no-op otherwise.
    pub fn remove(&self, acp_id: &str) {
        self.lock().retain(|pending| pending.acp_id != acp_id);
    }

    /// Confirms the person has agreed to open the URL a question named by
    /// `acp_id` asked about.
    ///
    /// [`LegacyUrlAcceptTransition::Missing`] when no entry matches `acp_id`
    /// under all six generations `origin` carries; otherwise the entry is
    /// marked accepted, and removed and reported
    /// [`LegacyUrlAcceptTransition::Completed`] if the server has already
    /// said it finished.
    pub fn accept(&self, origin: &InputOrigin<'_>, acp_id: &str) -> LegacyUrlAcceptTransition {
        let mut entries = self.lock();
        let Some(index) = entries.iter().position(|pending| pending.acp_id == acp_id) else {
            return LegacyUrlAcceptTransition::Missing;
        };

        let pending = &entries[index];
        if pending.runtime_generation != origin.runtime_generation
            || pending.connection_generation != origin.connection_generation
            || pending.client_generation != origin.client_generation
            || pending.catalog_generation != origin.catalog_generation
            || pending.request_generation != origin.request_generation
            || pending.auth_generation != origin.auth_generation
        {
            return LegacyUrlAcceptTransition::Missing;
        }

        entries[index].accepted = true;
        if !entries[index].completed {
            return LegacyUrlAcceptTransition::AwaitingCompletion;
        }
        let removed = entries.remove(index);
        LegacyUrlAcceptTransition::Completed(removed.acp_id)
    }

    /// Drops every pending question, keeping the table's capacity.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Records that the server named a completion for `completion.elicitation_id`.
    ///
    /// The entry is matched by `server_name` and `source_id` (which
    /// `completion.elicitation_id` names, on the server's own wire - not by
    /// `acp_id`), then judged by
    /// [`decide_transition`](trogonai_harness_mcp::elicitation::decide_transition) exactly
    /// as an ordinary elicitation answer would be. [`LegacyUrlConsumeTransition::Missing`]
    /// only when no entry matches at all, or its four generations do not; a
    /// rejected transition still removes the entry and reports
    /// [`LegacyUrlConsumeTransition::Consumed`]`(None)`, because the question
    /// was found - it just is not this server's to answer any more.
    fn consume(&self, completion: &LegacyUrlCompletion<'_>) -> LegacyUrlConsumeTransition {
        let mut entries = self.lock();
        let Some(index) = entries.iter().position(|pending| {
            pending.server_name == completion.server_name && pending.source_id == completion.elicitation_id
        }) else {
            return LegacyUrlConsumeTransition::Missing;
        };

        let generations_match = {
            let pending = &entries[index];
            pending.runtime_generation == completion.runtime_generation
                && pending.connection_generation == completion.connection_generation
                && pending.client_generation == completion.client_generation
                && pending.auth_generation == completion.auth_generation
        };
        if !generations_match {
            return LegacyUrlConsumeTransition::Missing;
        }

        let transition = {
            let expected = entries[index].binding();
            let answer = AnswerBinding {
                server_name: completion.server_name,
                scope: expected.scope,
                runtime_generation: completion.runtime_generation,
                connection_generation: completion.connection_generation,
                client_generation: completion.client_generation,
                catalog_generation: expected.catalog_generation,
                request_generation: expected.request_generation,
                auth_generation: completion.auth_generation,
                user_identity: None,
            };
            decide_transition(
                RequestState::Pending,
                &expected,
                &answer,
                server_awake_millis(self.clock.as_ref()),
                true,
            )
        };

        match transition {
            Transition::Consume if entries[index].accepted => {
                let removed = entries.remove(index);
                LegacyUrlConsumeTransition::Consumed(Some(removed.acp_id))
            }
            Transition::Consume => {
                entries[index].completed = true;
                LegacyUrlConsumeTransition::Consumed(None)
            }
            Transition::Reject(_) => {
                entries.remove(index);
                LegacyUrlConsumeTransition::Consumed(None)
            }
        }
    }
}

/// Installs a [`PendingLegacyUrls`] table as an
/// [`trogonai_harness_mcp::call_result::LegacyUrlCompletionSink`], and publishes a
/// completed interaction's id to the client through `notify`.
pub struct LegacyUrlSink<N> {
    pending: Rc<PendingLegacyUrls>,
    notify: N,
}

impl<N: NotificationSink> LegacyUrlSink<N> {
    /// A sink over `pending`, sending its completion notifications through
    /// `notify`.
    pub const fn new(pending: Rc<PendingLegacyUrls>, notify: N) -> Self {
        Self { pending, notify }
    }
}

impl<N: NotificationSink> LegacyUrlCompletionSink for LegacyUrlSink<N> {
    fn accept(&self, origin: &InputOrigin<'_>, elicitation_id: &str) -> LegacyUrlAcceptTransition {
        self.pending.accept(origin, elicitation_id)
    }

    fn consume(&self, completion: &LegacyUrlCompletion<'_>) -> LegacyUrlConsumeTransition {
        self.pending.consume(completion)
    }

    fn publish(&self, payload: String) {
        let mut params = serde_json::Map::new();
        params.insert("elicitationId".to_owned(), serde_json::Value::String(payload));
        self.notify
            .notify("elicitation/complete", &serde_json::Value::Object(params));
    }
}

#[cfg(test)]
mod tests;
