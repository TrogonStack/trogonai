//! Handing a legacy server's "that URL interaction finished" to whoever waits.
//!
//! On the legacy wires the answer to a URL question does not come back on the
//! call that asked. It arrives later, as a notification on whatever connection
//! the server has, and has to be matched to the call that is still waiting for
//! it. Everything that could have moved in between is checked: the runtime, the
//! connection, the client behind it and the credentials in force.
//!
//! A notification that nobody is waiting for yet is not thrown away. A server
//! may answer before the call has finished asking, so the answer is written
//! down and claimed by the waiter that turns up for it.
//!
//! An answer that arrives while credentials are being given up is fenced rather
//! than acted on, and replayed once the same credentials are back. The caller
//! that opened an interaction has its own two ways in: one to take an
//! interaction on, and one to come back and settle an answer already written
//! down for it.

use serde_json::Value;
use trogonai_harness_host::Tracer;

use crate::call_result::{
    InputOrigin, LegacyUrlAcceptStatus, LegacyUrlAcceptTransition, LegacyUrlCompletion, LegacyUrlCompletionSink,
    LegacyUrlConsumeTransition,
};
use crate::elicitation::{Limits, classify_legacy_url_completion_notification};
use crate::legacy_url_completion::{CandidateStatus, Publication, ReplayStep, WireCompletionIdentity};
use crate::server_runtime::legacy_url_registry::{
    LegacyUrlRegistry, RuntimeStatus, SourceAuthority, SourceCheck, SourceIdentity, SourceState, Waiters, WitnessCheck,
    source_state,
};
use crate::server_runtime::server::McpServer;
use crate::tool_subscription::NotificationSource;

/// Everything the runtime holds about legacy URL interactions, together.
///
/// The three are never reached for one at a time: routing an answer writes to
/// the registry, looks for a waiter, and tells the sink, and a caller holding
/// only some of them could route an answer into a half-updated picture.
pub struct LegacyUrlTracking<'hold, 'wait> {
    /// What the runtime has issued and not finished with.
    pub registry: &'hold mut LegacyUrlRegistry,
    /// Who is waiting on an answer right now.
    pub waiters: &'hold mut Waiters<'wait>,
    /// Where a finished interaction is handed on, when anywhere.
    pub sink: Option<&'hold dyn LegacyUrlCompletionSink>,
}

impl std::fmt::Debug for LegacyUrlTracking<'_, '_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("LegacyUrlTracking")
            .field("registry", &self.registry)
            .field("waiters", &self.waiters)
            .finish_non_exhaustive()
    }
}

/// Where a notification from this server's current connection comes from.
///
/// Here the callback is [`route_completion`] and what it needs is handed to it, so only the
/// source is left to describe.
#[must_use]
pub fn completion_source(server: &McpServer, client_generation: u64) -> NotificationSource<'_> {
    NotificationSource {
        server_name: &server.config.name,
        connection_generation: server.connection_generation,
        client_generation,
        auth_generation: server.auth_generation,
    }
}

/// Hands a finished URL interaction to whoever is waiting on it.
///
/// A notification about anything that has since moved on is dropped. One that
/// arrives while credentials are being given up is written down as fenced, so
/// it is not acted on until the same credentials have been readmitted.
pub fn route_completion(
    tracking: &mut LegacyUrlTracking<'_, '_>,
    check: &impl SourceAuthority,
    notification: &Value,
    now_ms: i64,
    tracer: &Tracer,
) {
    let Some(classified) = classify_legacy_url_completion_notification(notification, &Limits::default()) else {
        return;
    };
    let identity = check.identity();
    let source = &identity.source;
    let completion = WireCompletionIdentity {
        server_name: source.server_name,
        elicitation_id: classified.elicitation_id,
        runtime_generation: identity.runtime_generation,
        connection_generation: source.connection_generation,
        client_generation: source.client_generation,
        auth_generation: source.auth_generation,
    };
    match check.state() {
        SourceState::Stale => return,
        SourceState::LogoutFenced => {
            tracking.registry.journal_early(&completion, true, now_ms, tracer);
            return;
        }
        SourceState::Current => {}
    }

    let recorded = tracking.waiters.record_from_wire(&completion, now_ms);
    if recorded {
        tracking.registry.mark_wire_handled(&completion);
    }
    let Some(sink) = tracking.sink else {
        if !recorded {
            tracking.registry.journal_early(&completion, false, now_ms, tracer);
        }
        return;
    };
    let published = match sink.consume(&LegacyUrlCompletion {
        server_name: completion.server_name,
        elicitation_id: completion.elicitation_id,
        runtime_generation: completion.runtime_generation,
        connection_generation: completion.connection_generation,
        client_generation: completion.client_generation,
        auth_generation: completion.auth_generation,
    }) {
        LegacyUrlConsumeTransition::Missing => {
            if !recorded {
                tracking.registry.journal_early(&completion, false, now_ms, tracer);
            }
            None
        }
        LegacyUrlConsumeTransition::Consumed(payload) => {
            if !recorded {
                tracking.registry.mark_wire_handled(&completion);
            }
            payload
        }
    };
    if let Some(payload) = published {
        sink.publish(payload);
    }
}

/// Where a caller's own legacy URL question stands.
///
/// They are one value here so that no caller can judge a question against a different server
/// than the one it names.
#[derive(Clone, Copy, Debug)]
pub struct CompletionPlace<'call> {
    /// What the runtime is doing.
    pub status: RuntimeStatus,
    /// The server the question was asked of, when the runtime still has one.
    pub server: Option<&'call McpServer>,
    /// The question.
    pub origin: InputOrigin<'call>,
}

impl<'call> CompletionPlace<'call> {
    /// The source judgement this question stands or falls by.
    fn check(&self) -> SourceCheck<'call> {
        SourceCheck {
            status: self.status,
            server: self.server,
            identity: SourceIdentity {
                source: NotificationSource {
                    server_name: self.origin.server_name,
                    connection_generation: self.origin.connection_generation,
                    client_generation: self.origin.client_generation,
                    auth_generation: self.origin.auth_generation,
                },
                runtime_generation: self.origin.runtime_generation,
            },
        }
    }
}

/// Acts on the answers a logout was holding back.
///
/// An answer that arrives while credentials are being given up is written down
/// as fenced rather than acted on, because the call it belongs to may not be
/// allowed to go on under the credentials that replace them. Once the same
/// credentials are back, the fence comes off and every answer held behind it is
/// handed on as if it had just arrived.
///
/// Only answers about this server's current connection are replayed: a fenced
/// answer about a connection that has since been replaced is about a question
/// nobody is waiting on any more.
pub fn replay_logout_fenced(
    tracking: &mut LegacyUrlTracking<'_, '_>,
    server: &McpServer,
    status: RuntimeStatus,
    now_ms: i64,
) {
    loop {
        match replay_logout_fenced_step(tracking, server, status, now_ms) {
            ReplayStep::Done => return,
            ReplayStep::Progressed => {}
            ReplayStep::Publication(publication) => publication.sink.publish(publication.id),
        }
    }
}

/// Replays until something has to be handed off, or there is nothing left.
///
/// Nothing here is locked, but the split is kept: what the sink is given back is the sink's to
/// deliver, and a step that has handed one over has to start again anyway because the sink may
/// have changed what it holds.
fn replay_logout_fenced_step<'hold>(
    tracking: &mut LegacyUrlTracking<'hold, '_>,
    server: &McpServer,
    status: RuntimeStatus,
    now_ms: i64,
) -> ReplayStep<'hold> {
    let mut from = 0;
    loop {
        let Some(offset) = tracking.registry.candidates()[from..].iter().position(|candidate| {
            candidate.status == CandidateStatus::LogoutFenced && candidate.server_name == server.config.name
        }) else {
            return ReplayStep::Done;
        };
        let candidate = tracking.registry.candidates()[from + offset].clone();
        from += offset + 1;
        let completion = WireCompletionIdentity {
            server_name: &candidate.server_name,
            elicitation_id: &candidate.elicitation_id,
            runtime_generation: candidate.runtime_generation,
            connection_generation: candidate.connection_generation,
            client_generation: candidate.client_generation,
            auth_generation: candidate.auth_generation,
        };
        let check = SourceCheck {
            status,
            server: Some(server),
            identity: SourceIdentity {
                source: NotificationSource {
                    server_name: &candidate.server_name,
                    connection_generation: candidate.connection_generation,
                    client_generation: candidate.client_generation,
                    auth_generation: candidate.auth_generation,
                },
                runtime_generation: candidate.runtime_generation,
            },
        };
        if !source_state(&check).current() {
            continue;
        }
        let recorded = tracking.waiters.record_from_wire(&completion, now_ms);
        if recorded {
            tracking.registry.mark_wire_handled(&completion);
        }
        let Some(sink) = tracking.sink else {
            if recorded {
                return ReplayStep::Progressed;
            }
            continue;
        };
        match sink.consume(&LegacyUrlCompletion {
            server_name: completion.server_name,
            elicitation_id: completion.elicitation_id,
            runtime_generation: completion.runtime_generation,
            connection_generation: completion.connection_generation,
            client_generation: completion.client_generation,
            auth_generation: completion.auth_generation,
        }) {
            LegacyUrlConsumeTransition::Missing => {
                if recorded {
                    return ReplayStep::Progressed;
                }
            }
            LegacyUrlConsumeTransition::Consumed(payload) => {
                if !recorded {
                    tracking.registry.mark_wire_handled(&completion);
                }
                let Some(id) = payload else {
                    return ReplayStep::Progressed;
                };
                return ReplayStep::Publication(Publication { sink, id });
            }
        }
    }
}

/// Settles one of the caller's own legacy URL questions.
///
/// This is the caller coming back to an answer it already holds, rather than an
/// answer arriving off the wire. Nothing is settled unless somebody wrote the
/// answer down: a caller asking about an elicitation no waiter recorded and
/// nothing is held for is asking about somebody else's question.
pub fn reconcile_completion(
    tracking: &mut LegacyUrlTracking<'_, '_>,
    place: &CompletionPlace<'_>,
    elicitation_id: &str,
    sink: &dyn LegacyUrlCompletionSink,
) {
    if !source_state(&place.check()).current() {
        return;
    }
    reconcile_current(tracking, &place.origin, elicitation_id, sink);
}

/// Reconciles against a witness while the server is exclusively borrowed by its call.
pub fn reconcile_completion_from_witness(
    tracking: &mut LegacyUrlTracking<'_, '_>,
    check: &WitnessCheck<'_>,
    origin: &InputOrigin<'_>,
    elicitation_id: &str,
    sink: &dyn LegacyUrlCompletionSink,
) {
    if !origin_matches(check, origin) || !check.state().current() {
        return;
    }
    reconcile_current(tracking, origin, elicitation_id, sink);
}

fn reconcile_current(
    tracking: &mut LegacyUrlTracking<'_, '_>,
    origin: &InputOrigin<'_>,
    elicitation_id: &str,
    sink: &dyn LegacyUrlCompletionSink,
) {
    if !tracking.waiters.completion_recorded(origin, elicitation_id)
        && !tracking.registry.early_recorded(origin, elicitation_id)
    {
        return;
    }
    let LegacyUrlConsumeTransition::Consumed(payload) = sink.consume(&LegacyUrlCompletion {
        server_name: origin.server_name,
        elicitation_id,
        runtime_generation: origin.runtime_generation,
        connection_generation: origin.connection_generation,
        client_generation: origin.client_generation,
        auth_generation: origin.auth_generation,
    }) else {
        return;
    };
    tracking.registry.mark_handled(origin, elicitation_id);
    if let Some(id) = payload {
        sink.publish(id);
    }
}

/// Accepts only an origin still bound to the guarded source and catalog.
#[must_use]
pub fn accept_completion_from_witness(
    check: &WitnessCheck<'_>,
    origin: &InputOrigin<'_>,
    elicitation_id: &str,
    sink: &dyn LegacyUrlCompletionSink,
) -> Option<LegacyUrlAcceptTransition> {
    if !origin_matches(check, origin)
        || !check.state().current()
        || check.witness?.catalog_generation() != origin.catalog_generation
    {
        return None;
    }
    Some(sink.accept(origin, elicitation_id))
}

fn origin_matches(check: &WitnessCheck<'_>, origin: &InputOrigin<'_>) -> bool {
    let identity = check.identity;
    identity.source.server_name == origin.server_name
        && identity.runtime_generation == origin.runtime_generation
        && identity.source.connection_generation == origin.connection_generation
        && identity.source.client_generation == origin.client_generation
        && identity.source.auth_generation == origin.auth_generation
}

/// Takes on a legacy URL interaction the caller has just opened.
///
/// The catalog the interaction was planned against has to be the one the server
/// still has, because an interaction opened against a catalog that has since
/// been refreshed belongs to a call that will not be resumed.
///
/// Nothing is reported for an interaction the sink knows nothing about, which
/// is the caller being told the interaction is not one it may go on waiting for.
#[must_use]
pub fn accept_completion(
    place: &CompletionPlace<'_>,
    elicitation_id: &str,
    sink: &dyn LegacyUrlCompletionSink,
) -> Option<LegacyUrlAcceptStatus> {
    if !source_state(&place.check()).current() {
        return None;
    }
    let server = place.server?;
    if server.catalog_generation != place.origin.catalog_generation {
        return None;
    }
    match sink.accept(&place.origin, elicitation_id) {
        LegacyUrlAcceptTransition::Missing => None,
        LegacyUrlAcceptTransition::AwaitingCompletion => Some(LegacyUrlAcceptStatus::AwaitingCompletion),
        LegacyUrlAcceptTransition::Completed(payload) => {
            sink.publish(payload);
            Some(LegacyUrlAcceptStatus::Completed)
        }
    }
}

#[cfg(test)]
mod tests;
