//! Authenticated actor in a decider host's stored event envelope (ADR 0082).
//! Only trust a history whose publishers are restricted to that host.

use trogon_decider_runtime::{CommandPrincipal, FromEntriesError, Headers, StreamEvent};
use trogon_identity_types::SubjectPrincipal;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "the event actor label is private to this adapter"
    )
)]
const ACTOR: &str = "command-actor";

/// Constructs fresh envelope metadata from the principal derived by the host.
pub fn actor_headers(principal: &CommandPrincipal) -> Result<Headers, FromEntriesError> {
    let actor = SubjectPrincipal::from_principal(principal.kind(), principal.id());
    Headers::from_entries([(ACTOR, actor.to_string())])
}

#[derive(Debug, thiserror::Error)]
#[error("invalid command actor in event envelope")]
pub struct InvalidActorError;

/// Reads the subject-form actor of a stored command. Legacy records have none.
pub fn recorded_actor(record: &StreamEvent) -> Result<Option<SubjectPrincipal>, InvalidActorError> {
    let mut entries = record
        .event
        .headers
        .iter()
        .filter(|(name, _)| name.as_str().eq_ignore_ascii_case(ACTOR));
    let Some((name, value)) = entries.next() else {
        return Ok(None);
    };
    if name.as_str() != ACTOR || entries.next().is_some() {
        return Err(InvalidActorError);
    }
    let (kind, id) = value.as_str().split_once('.').ok_or(InvalidActorError)?;
    SubjectPrincipal::from_tokens(kind, id)
        .map(Some)
        .map_err(|_| InvalidActorError)
}
