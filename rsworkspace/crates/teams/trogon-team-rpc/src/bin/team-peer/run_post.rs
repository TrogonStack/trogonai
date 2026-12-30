//! Reserve one managed turn, emit the binding, then prepare a registered post.

use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use std::io::{Read, Write};
use std::num::NonZeroU64;
use trogon_team::IdempotencyKey;
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::teams::{PostToChannelRequest, ProjectId, TeamId};

use super::constants::MAX_REGISTRATION_BYTES;

#[derive(serde::Serialize)]
struct Reservation<'a> {
    peer_id: &'a str,
    connector_id: &'a str,
    generation: u64,
    handoff_id: &'a str,
    reserved_turn: u64,
}

/// Trusted execution owner facts for one registered channel post.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    pub(super) operation_id: String,
    pub(super) operation_revision: NonZeroU64,
    pub(super) revision: NonZeroU64,
    pub(super) request_id: String,
    pub(super) text: String,
}

/// Emit exactly one flushed reservation line. Never includes text or credentials.
pub(super) fn emit_reservation(
    attachment: &AttachmentRef,
    handoff_id: &str,
    reserved_turn: u64,
    mut output: impl Write,
) -> Result<()> {
    let peer_id = attachment
        .peer_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("missing peer ID"))?;
    let connector_id = attachment
        .connector_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("missing connector ID"))?;
    let generation = attachment
        .generation
        .filter(|generation| *generation > 0)
        .ok_or_else(|| anyhow!("missing generation"))?;
    ensure!(reserved_turn > 0, "invalid reserved turn");
    ensure!(!handoff_id.is_empty(), "missing handoff");
    let line = Reservation {
        peer_id,
        connector_id,
        generation,
        handoff_id,
        reserved_turn,
    };
    serde_json::to_writer(&mut output, &line)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}

/// Read one strict bounded JSON object from stdin until EOF.
pub(super) fn read_registration(input: impl Read) -> Result<Registration> {
    let mut bytes = Vec::new();
    let size = input
        .take(MAX_REGISTRATION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("invalid channel post registration"))?;
    ensure!(
        (size as u64) <= MAX_REGISTRATION_BYTES && bytes.trim_ascii_start().first() == Some(&b'{'),
        "invalid channel post registration"
    );
    // The derived struct decoder rejects repeated fields. Require object
    // syntax above because Serde can also decode a positional sequence.
    let registration = serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid channel post registration"))?;
    validate(&registration)?;
    Ok(registration)
}

/// Block on stdin in a dedicated OS thread so a lost broker cannot hang shutdown.
pub(super) async fn await_registration() -> Result<Registration> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(read_registration(std::io::stdin()));
        })
        .map_err(|_| anyhow!("cannot start registration reader"))?;
    rx.await.map_err(|_| anyhow!("channel post registration closed"))?
}

/// Build the exact post request from the registered facts. No mentions or reply.
pub(super) fn post_request(
    project: String,
    team: String,
    channel: String,
    registration: Registration,
) -> PostToChannelRequest {
    PostToChannelRequest {
        project_id: ProjectId { value: project }.into(),
        team_id: TeamId { value: Some(team) }.into(),
        channel_id: Some(channel),
        expected_revision: Some(registration.revision.get()),
        request_id: Some(registration.request_id),
        text: Some(registration.text),
        mentions: vec![],
        reply_to: None,
    }
}

fn validate(registration: &Registration) -> Result<()> {
    ensure!(
        is_operation_id(&registration.operation_id),
        "invalid channel post registration"
    );
    IdempotencyKey::new(&registration.request_id).map_err(|_| anyhow!("invalid channel post registration"))?;
    ensure!(
        !registration.text.trim().is_empty() && registration.text.len() <= 2048,
        "invalid channel post registration"
    );
    Ok(())
}

fn is_operation_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests;
