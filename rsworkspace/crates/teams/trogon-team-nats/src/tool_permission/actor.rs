//! Authenticated actor stamped on tool-permission event envelopes (ADR 0082).
//!
//! Only trust a history whose publishers are restricted to the Team host.
//! Matches `trogon_decider_nats_server::event_actor` without pulling the Wasm host.

use trogon_decider_runtime::{CommandPrincipal, FromEntriesError, Headers, StreamEvent};
use trogon_identity_types::SubjectPrincipal;

use crate::constants::TOOL_PERMISSION_ACTOR as ACTOR;
/// Constructs fresh envelope metadata from the principal derived by the host.
pub(super) fn actor_headers(principal: &CommandPrincipal) -> Result<Headers, FromEntriesError> {
    let actor = SubjectPrincipal::from_principal(principal.kind(), principal.id());
    Headers::from_entries([(ACTOR, actor.to_string())])
}

#[derive(Debug, thiserror::Error)]
#[error("invalid command actor in event envelope")]
pub(super) struct InvalidActorError;

/// Reads the subject-form actor of a stored command. Missing or malformed actors fail closed.
pub(super) fn recorded_actor(record: &StreamEvent) -> Result<SubjectPrincipal, InvalidActorError> {
    let mut entries = record
        .event
        .headers
        .iter()
        .filter(|(name, _)| name.as_str().eq_ignore_ascii_case(ACTOR));
    let Some((name, value)) = entries.next() else {
        return Err(InvalidActorError);
    };
    if name.as_str() != ACTOR || entries.next().is_some() {
        return Err(InvalidActorError);
    }
    let (kind, id) = value.as_str().split_once('.').ok_or(InvalidActorError)?;
    SubjectPrincipal::from_tokens(kind, id).map_err(|_| InvalidActorError)
}
