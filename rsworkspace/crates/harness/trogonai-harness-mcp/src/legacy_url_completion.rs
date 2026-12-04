//! Waiting on a legacy server to say a URL interaction finished.
//!
//! So a notification is correlated against what is actually waiting before it
//! records anything, and every comparison here is a full identity match rather
//! than a name match. A candidate that agrees on the server and the elicitation
//! but disagrees on any generation belongs to a different attempt.

use std::sync::Arc;

use crate::call_result::{LegacyUrlCompletionSignal, LegacyUrlCompletionStatus};
use crate::call_result::{LegacyUrlCompletionSink, LegacyUrlCompletionStatus as Status};
use crate::elicitation::{
    Binding, LegacyUrlCompletionIdentity, LegacyUrlCompletionTransition, decide_legacy_url_completion,
};
use crate::tool_subscription::NotificationSource;

/// One group of legacy URL elicitations being waited on together.
#[derive(Debug)]
pub struct Waiter<'wait> {
    /// What an answer has to match.
    pub binding: Binding<'wait>,
    ids: Vec<&'wait str>,
    completed: Vec<bool>,
    signal: Arc<LegacyUrlCompletionSignal>,
}

impl<'wait> Waiter<'wait> {
    /// A waiter on every one of these elicitations, none of them finished.
    #[must_use]
    pub fn new(binding: Binding<'wait>, ids: Vec<&'wait str>) -> Self {
        let completed = vec![false; ids.len()];
        Self {
            binding,
            ids,
            completed,
            signal: Arc::new(LegacyUrlCompletionSignal::new()),
        }
    }

    /// The elicitations being waited on, in the order they were asked.
    #[must_use]
    pub fn ids(&self) -> &[&'wait str] {
        &self.ids
    }

    /// Which of them have finished.
    #[must_use]
    pub fn completed(&self) -> &[bool] {
        &self.completed
    }

    /// The wake state, shareable with whoever is blocked on this group.
    #[must_use]
    pub fn signal(&self) -> &Arc<LegacyUrlCompletionSignal> {
        &self.signal
    }

    /// Records one completion notification, reporting whether it counted.
    ///
    /// A group that has already settled records nothing more: the waiter is
    /// woken once, and a notification that arrives after that is answering a
    /// question that is no longer open.
    pub fn apply(&mut self, completion: &LegacyUrlCompletionIdentity<'_>, now_ms: i64) -> bool {
        if self.signal.status() != Status::Pending {
            return false;
        }
        let transition =
            decide_legacy_url_completion(&self.binding, &self.ids, &self.completed, completion, now_ms, true);
        match transition {
            LegacyUrlCompletionTransition::Record { index, all_complete } => {
                self.completed[index] = true;
                if all_complete {
                    self.signal.set_status(LegacyUrlCompletionStatus::Completed);
                    self.signal.wake();
                }
                true
            }
            LegacyUrlCompletionTransition::Reject(_) => false,
        }
    }

    /// Whether a notification off the wire is even about this group.
    ///
    /// The identity has to match in full before the elicitation is looked for,
    /// because the wire identifier alone repeats across recovered connections.
    #[must_use]
    pub fn targets(&self, completion: &WireCompletionIdentity<'_>) -> bool {
        if self.binding.server_name != completion.server_name
            || self.binding.runtime_generation != completion.runtime_generation
            || self.binding.connection_generation != completion.connection_generation
            || self.binding.client_generation != completion.client_generation
            || self.binding.auth_generation != completion.auth_generation
        {
            return false;
        }
        self.ids.contains(&completion.elicitation_id)
    }
}

/// What a completion notification off the wire claims about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WireCompletionIdentity<'notification> {
    /// The server it claims to be from.
    pub server_name: &'notification str,
    /// The elicitation it says finished.
    pub elicitation_id: &'notification str,
    /// The runtime it claims asked.
    pub runtime_generation: u64,
    /// The connection it claims to have arrived over.
    pub connection_generation: u64,
    /// The client it claims asked.
    pub client_generation: u64,
    /// The credentials it claims were in force.
    pub auth_generation: u64,
}

/// A completion that arrived before anybody was waiting for it.
///
/// A server may answer faster than the client can start waiting, so the
/// notification is held rather than dropped, and claimed by the waiter that
/// turns up for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EarlyCompletion {
    /// The server it came from.
    pub server_name: String,
    /// The elicitation it closed.
    pub elicitation_id: String,
    /// The runtime that asked.
    pub runtime_generation: u64,
    /// The connection it arrived over.
    pub connection_generation: u64,
    /// The client that asked.
    pub client_generation: u64,
    /// The credentials in force when it was asked.
    pub auth_generation: u64,
    /// The replay window it belongs to.
    pub window_generation: u64,
    /// When it stops being worth holding.
    pub deadline_ms: i64,
    /// Whether a logout has since invalidated it.
    pub logout_fenced: bool,
}

/// Where one issued legacy URL elicitation has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CandidateStatus {
    /// Asked; nothing has come back.
    #[default]
    Issued,
    /// A completion arrived before the waiter did.
    Early,
    /// A logout invalidated it before it finished.
    LogoutFenced,
    /// Already dealt with.
    Handled,
}

/// One issued legacy URL elicitation a completion could be about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The server it was asked by.
    pub server_name: String,
    /// The elicitation identifier it was issued under.
    pub elicitation_id: String,
    /// The runtime that asked.
    pub runtime_generation: u64,
    /// The connection it was asked over.
    pub connection_generation: u64,
    /// The client that asked.
    pub client_generation: u64,
    /// The credentials in force when it was asked.
    pub auth_generation: u64,
    /// Where it has got to.
    pub status: CandidateStatus,
}

impl Candidate {
    /// Whether a notification off the wire is about this exact elicitation.
    #[must_use]
    pub fn matches_wire(&self, completion: &WireCompletionIdentity<'_>) -> bool {
        self.runtime_generation == completion.runtime_generation
            && self.connection_generation == completion.connection_generation
            && self.client_generation == completion.client_generation
            && self.auth_generation == completion.auth_generation
            && self.server_name == completion.server_name
            && self.elicitation_id == completion.elicitation_id
    }

    /// Whether this candidate is one waiter's elicitation, by identifier.
    #[must_use]
    pub fn matches_waiter_id(&self, waiter: &Waiter<'_>, id: &str) -> bool {
        self.runtime_generation == waiter.binding.runtime_generation
            && self.connection_generation == waiter.binding.connection_generation
            && self.client_generation == waiter.binding.client_generation
            && self.auth_generation == waiter.binding.auth_generation
            && self.server_name == waiter.binding.server_name
            && self.elicitation_id == id
    }
}

/// A payload that is now the sink's to deliver, and what it closes.
pub struct Publication<'sink> {
    /// Where the payload goes.
    pub sink: &'sink dyn LegacyUrlCompletionSink,
    /// The elicitation it closes.
    pub id: String,
}

impl std::fmt::Debug for Publication<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Publication")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// One step of replaying what arrived while nobody was waiting.
#[derive(Debug)]
pub enum ReplayStep<'sink> {
    /// Nothing left to replay.
    Done,
    /// Something moved; go round again.
    Progressed,
    /// This has to be handed off before the replay can continue.
    Publication(Publication<'sink>),
}

/// The connection generation an early completion may be replayed against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Window<'source> {
    /// The connection the notifications arrived on.
    pub source: NotificationSource<'source>,
    /// The runtime that owned it.
    pub runtime_generation: u64,
    /// Which window this is.
    pub generation: u64,
}

#[cfg(test)]
mod tests;
