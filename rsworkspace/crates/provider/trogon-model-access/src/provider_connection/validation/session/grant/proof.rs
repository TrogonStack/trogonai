use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

use super::{GrantError, PrimaryGrantTicket, PrimaryInvocation, PrimaryTarget};

/// The audience is length-prefixed. UUIDs and digests use their fixed-width binary encodings.
pub(super) fn message(ticket: &PrimaryGrantTicket, invocation: &PrimaryInvocation<'_>) -> Vec<u8> {
    let audience = ticket.audience.as_str().as_bytes();
    let body_digest: [u8; 32] = Sha256::digest(invocation.body).into();
    let profile = match &ticket.target {
        PrimaryTarget::Responses => "OPENAI_RESPONSES\0POST\0/v1/responses\0streaming\0".to_owned(),
        PrimaryTarget::ChatCompletions(uri, output_limit) => format!(
            "OPENAI_CHAT_COMPLETIONS\0POST\0{uri}\0{}\0streaming\0",
            match output_limit {
                crate::provider_connection::chat_completions::OutputLimitField::MaxTokens => "max_tokens",
                crate::provider_connection::chat_completions::OutputLimitField::MaxCompletionTokens => {
                    "max_completion_tokens"
                }
            }
        ),
        PrimaryTarget::OAuth(protocol) => protocol.proof_profile(false),
        PrimaryTarget::OAuthStream(protocol) => protocol.proof_profile(true),
        PrimaryTarget::AnthropicMessages(uri) => format!(
            "ANTHROPIC_MESSAGES\0POST\0{uri}\0{}\0streaming\0",
            crate::provider_connection::anthropic::VERSION
        ),
        PrimaryTarget::GoogleGemini(uri) => format!("GOOGLE_GEMINI\0POST\0{uri}\0finite\0"),
        PrimaryTarget::GoogleVertex(uri) => format!("GOOGLE_VERTEX\0POST\0{uri}\0finite\0"),
        PrimaryTarget::Converse(uri) => format!("BEDROCK_CONVERSE\0POST\0{uri}\0non-streaming\0"),
        PrimaryTarget::InvokeModel(uri) => format!("BEDROCK_INVOKE_MODEL\0POST\0{uri}\0non-streaming\0"),
    };
    [
        b"trogonai.model-access.request.v1\0PRIMARY\0".as_slice(),
        profile.as_bytes(),
        ticket.id.as_bytes(),
        &(audience.len() as u64).to_be_bytes(),
        audience,
        &ticket.ready_digest,
        &ticket.selection_digest,
        &ticket.route_digest,
        invocation.id.as_bytes(),
        &body_digest,
    ]
    .concat()
}

pub(super) fn verify(
    ticket: &PrimaryGrantTicket,
    invocation: &PrimaryInvocation<'_>,
    key: &VerifyingKey,
    signature: &Signature,
) -> Result<(), GrantError> {
    key.verify_strict(&message(ticket, invocation), signature)
        .map_err(|_| GrantError::Proof)
}

#[cfg(test)]
mod tests;
