//! Closed ACP registered-post elicitation form: exact match and answer only.
//!
//! Accepts only the host-owned form for this turn. Alternate modes, scopes,
//! text, labels, defaults, unknown properties, and unbound `_meta` fail closed.
//! Answering never grants tools or changes approval requirements.

use std::collections::BTreeMap;

use acp_nats::{AcpSessionId, ClientHandler};
use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction,
    ElicitationContentValue, ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, PromptRequest,
    StringPropertySchema,
};
use anyhow::{Result, ensure};
use serde_json::Value;
use trogon_peer::MessageId;
use uuid::{Uuid, Version};

use super::constants::{
    META_POST_NONCE, META_REVIEW_NONCE, POST_FIELD as STATUS, POST_MESSAGE as MESSAGE, POST_VALUES,
};
use super::error::{AcpTurnError, redact_agent_error};
use super::peer_message_id;

/// Ask the host once to dispatch the registered channel post bound to this prompt.
///
/// Verifies Session and Peer message identity, copies only the host post nonce,
/// and accepts only a confirmed post. Never retries, grants tools, or
/// treats other prompt fields as authority.
pub async fn request_registered_post(
    client: &(impl ClientHandler + Sync),
    session: &AcpSessionId,
    handoff: &str,
    prompt: &PromptRequest,
) -> Result<()> {
    ensure!(
        prompt.session_id.to_string() == session.as_str(),
        AcpTurnError::InvalidSession
    );
    let message_id = MessageId::new(handoff).map_err(|_| AcpTurnError::InvalidMessageId)?;
    let meta = prompt.meta.as_ref().ok_or(AcpTurnError::InvalidMessageId)?;
    ensure!(
        peer_message_id(meta) == Some(message_id.as_str()),
        AcpTurnError::InvalidMessageId
    );
    let nonce = host_post_nonce(meta).ok_or(AcpTurnError::Failed)?;
    let response = client
        .elicitation_create(closed_post(session.as_str(), nonce))
        .await
        .map_err(|error| redact_agent_error(&error))?;
    ensure!(response == post_answer(true), AcpTurnError::Failed);
    Ok(())
}

/// True only when `request` is the closed post form for `session` bound to `nonce`.
pub(super) fn matches_post(request: &CreateElicitationRequest, session: &str, nonce: &str) -> bool {
    *request == closed_post(session, nonce)
}

/// Cancellation also covers lost receipts after a possible commit.
pub(super) fn post_answer(success: bool) -> CreateElicitationResponse {
    if success {
        let mut content = BTreeMap::new();
        content.insert(STATUS.to_owned(), ElicitationContentValue::from(POST_VALUES[0]));
        CreateElicitationResponse::new(ElicitationAcceptAction::new().content(content))
    } else {
        CreateElicitationResponse::new(ElicitationAction::Cancel)
    }
}

fn closed_post(session: &str, nonce: &str) -> CreateElicitationRequest {
    let property = StringPropertySchema::new().enum_values(POST_VALUES.map(str::to_owned).to_vec());
    let schema = ElicitationSchema::new().property(STATUS, property, true);
    let form = ElicitationFormMode::new(ElicitationSessionScope::new(session.to_owned()), schema);
    let mut meta = serde_json::Map::new();
    meta.insert(META_POST_NONCE.to_owned(), Value::String(nonce.to_owned()));
    CreateElicitationRequest::new(form, MESSAGE).meta(meta)
}

fn host_post_nonce(meta: &agent_client_protocol::v1::schema::Meta) -> Option<&str> {
    if meta.contains_key(META_REVIEW_NONCE) {
        return None;
    }
    let nonce = meta.get(META_POST_NONCE)?.as_str()?;
    let parsed = Uuid::parse_str(nonce).ok()?;
    (parsed.get_variant() == uuid::Variant::RFC4122
        && parsed.get_version() == Some(Version::Random)
        && parsed.to_string() == nonce)
        .then_some(nonce)
}

#[cfg(test)]
mod responder_tests;
#[cfg(test)]
mod tests;
