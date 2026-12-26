use super::protocol::PersonalProtocol;
use super::{GrantError, constants::MAX_BODY_BYTES};
use crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES;
use crate::provider_connection::{chat_completions, google_vertex, messages};
use sha2::{Digest as _, Sha256};
use trogonai_harness_gateway::PRIMARY_MAX_OUTPUT_TOKENS;
use uuid::Uuid;

/// Recorded assistant message UUID and exact serialized POST body.
pub struct PrimaryInvocation<'a> {
    pub id: Uuid,
    pub body: &'a [u8],
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TextRequest<T> {
    pub(super) model: T,
    pub(super) input: T,
    pub(super) stream: bool,
    pub(super) store: bool,
    pub(super) max_output_tokens: u64,
}

impl PrimaryInvocation<'_> {
    pub(super) fn check_size(&self) -> Result<(), GrantError> {
        if self.id.is_nil() || !(1..=MAX_BODY_BYTES).contains(&self.body.len()) {
            return Err(GrantError::Request);
        }
        Ok(())
    }

    pub(super) fn check_converse(&self) -> Result<[u8; 32], GrantError> {
        self.check_bedrock(super::bedrock::request_body)
    }

    pub(super) fn check_invoke_model(&self) -> Result<[u8; 32], GrantError> {
        self.check_bedrock(super::bedrock::invoke_request_body)
    }

    fn check_bedrock(&self, encode: fn(&str, u32) -> serde_json::Result<Vec<u8>>) -> Result<[u8; 32], GrantError> {
        // Bedrock addresses the model in the URI. Only the host's canonical
        // encoding of a single text prompt is eligible for this grant.
        let request: serde_json::Value = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        let text = request["messages"][0]["content"][0]["text"]
            .as_str()
            .ok_or(GrantError::Request)?;
        let canonical = encode(text, PRIMARY_MAX_OUTPUT_TOKENS as u32).map_err(|_| GrantError::Request)?;
        if text.is_empty() || self.body != canonical {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(text.as_bytes()).into())
    }

    pub(super) fn check_oauth(
        &self,
        model: &str,
        protocol: PersonalProtocol,
        streaming: bool,
    ) -> Result<[u8; 32], GrantError> {
        if !protocol.valid_model(model) {
            return Err(GrantError::Request);
        }
        match protocol {
            PersonalProtocol::Responses => self.check_responses(model, streaming, true),
            PersonalProtocol::Messages => {
                let request: serde_json::Value = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
                let text = request["messages"][0]["content"].as_str().ok_or(GrantError::Request)?;
                if text.trim().is_empty()
                    || text.len() > MAX_TURN_PROMPT_BYTES
                    || self.body != messages::encode(model, text, streaming).map_err(|_| GrantError::Request)?
                {
                    return Err(GrantError::Request);
                }
                Ok(Sha256::digest(text.as_bytes()).into())
            }
        }
    }

    pub(super) fn check_profile(&self, model: &str, streaming: bool) -> Result<[u8; 32], GrantError> {
        self.check_responses(model, streaming, !streaming)
    }

    pub(super) fn check_messages(&self, model: &str) -> Result<[u8; 32], GrantError> {
        let request: serde_json::Value = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        let text = request["messages"][0]["content"].as_str().ok_or(GrantError::Request)?;
        if !crate::provider_connection::messages::valid_model(model)
            || text.trim().is_empty()
            || text.len() > MAX_TURN_PROMPT_BYTES
            || self.body
                != crate::provider_connection::messages::encode(model, text, true).map_err(|_| GrantError::Request)?
        {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(text.as_bytes()).into())
    }

    pub(super) fn check_chat_completions(
        &self,
        model: &str,
        output_limit: chat_completions::OutputLimitField,
    ) -> Result<[u8; 32], GrantError> {
        let request: serde_json::Value = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        let text = request["messages"][0]["content"].as_str().ok_or(GrantError::Request)?;
        if text.trim().is_empty()
            || text.len() > MAX_TURN_PROMPT_BYTES
            || !chat_completions::validate_request(self.body, model, output_limit)
            || self.body
                != chat_completions::request_body(model, text, PRIMARY_MAX_OUTPUT_TOKENS, output_limit)
                    .map_err(|_| GrantError::Request)?
        {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(text.as_bytes()).into())
    }

    pub(super) fn check_google(&self) -> Result<[u8; 32], GrantError> {
        self.check_google_body(crate::provider_connection::google::request_body)
    }

    pub(super) fn check_google_vertex(&self) -> Result<[u8; 32], GrantError> {
        self.check_google_body(google_vertex::request_body)
    }

    fn check_google_body(&self, encode: fn(&str, u64) -> serde_json::Result<Vec<u8>>) -> Result<[u8; 32], GrantError> {
        let request: serde_json::Value = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        let contents = request["contents"].as_array().ok_or(GrantError::Request)?;
        let [content] = contents.as_slice() else {
            return Err(GrantError::Request);
        };
        let parts = content["parts"].as_array().ok_or(GrantError::Request)?;
        let [part] = parts.as_slice() else {
            return Err(GrantError::Request);
        };
        let text = part["text"].as_str().ok_or(GrantError::Request)?;
        if content["role"].as_str().unwrap_or("user") != "user"
            || text.trim().is_empty()
            || text.len() > MAX_TURN_PROMPT_BYTES
            || self.body != encode(text, PRIMARY_MAX_OUTPUT_TOKENS).map_err(|_| GrantError::Request)?
        {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(text.as_bytes()).into())
    }

    fn check_responses(&self, model: &str, streaming: bool, bounded_prompt: bool) -> Result<[u8; 32], GrantError> {
        // Serde also accepts positional arrays for structs. Responses requires an object.
        if self.body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return Err(GrantError::Request);
        }
        let request: TextRequest<String> = serde_json::from_slice(self.body).map_err(|_| GrantError::Request)?;
        if request.model != model
            || request.stream != streaming
            || (bounded_prompt && (request.input.trim().is_empty() || request.input.len() > MAX_TURN_PROMPT_BYTES))
            || request.store
            || request.input.is_empty()
            || request.max_output_tokens != PRIMARY_MAX_OUTPUT_TOKENS
        {
            return Err(GrantError::Request);
        }
        Ok(Sha256::digest(request.input.as_bytes()).into())
    }
}
