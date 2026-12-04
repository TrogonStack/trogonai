//! A client-provided system prompt for ACP sessions.

use serde_json::Value;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};

mod constants;
pub use constants::MAX_BYTES;
use constants::{BLOCK_SEPARATOR, FILE_NAME};

/// Why a client's `session/new` params could not be read as a system prompt.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientSystemPromptError {
    /// `params` was not a JSON object.
    #[error("Invalid params")]
    InvalidParams,
    /// `systemPrompt` was present but was not an array of content blocks.
    #[error("systemPrompt must be an array of content blocks")]
    InvalidSystemPrompt,
    /// `systemPrompt` was an empty array.
    #[error("systemPrompt must contain at least one content block")]
    EmptySystemPrompt,
    /// The joined text was empty or whitespace only.
    #[error("systemPrompt text cannot be empty")]
    BlankSystemPrompt,
    /// A content block was not `{"type":"text","text":"..."}`.
    #[error("systemPrompt supports text content blocks only")]
    UnsupportedSystemPromptBlock,
    /// The joined text exceeded [`MAX_BYTES`].
    #[error("systemPrompt exceeds the 64 KiB limit")]
    SystemPromptTooLarge,
    /// The joined text was not valid UTF-8, or held a NUL byte.
    #[error("systemPrompt text must be valid UTF-8 without NUL bytes")]
    InvalidSystemPromptText,
    /// Both `systemPrompt` and `_meta.trogonai.systemPrompt` were present.
    #[error("Send systemPrompt or _meta.trogonai.systemPrompt, not both")]
    DuplicateSystemPrompt,
    /// `systemPromptMode` was present without `systemPrompt`.
    #[error("systemPromptMode requires systemPrompt")]
    SystemPromptModeWithoutPrompt,
    /// `systemPromptMode` was present and was not `"append"`.
    #[error("systemPromptMode supports only \"append\"")]
    UnsupportedSystemPromptMode,
}

/// Why a persisted client system prompt could not be restored.
#[derive(Debug, thiserror::Error)]
pub enum ClientSystemPromptLoadError {
    /// The branch could not be reached.
    #[error(transparent)]
    ChildStore(#[from] ChildStoreError),
    /// What was restored was not valid system prompt text.
    #[error("systemPrompt text must be valid UTF-8 without NUL bytes")]
    InvalidSystemPromptText,
}

/// A bounded, validated system prompt an embedding client sent beside
/// `session/new`, `session/load`, or `session/resume`.
///
/// Display and prompt data only: holding one of these grants no tool or
/// filesystem permission authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSystemPrompt(String);

impl ClientSystemPrompt {
    /// Reads the client system prompt from a request's `params`, or returns
    /// `None` when the client sent none.
    ///
    /// `systemPrompt` is the RFD field. `_meta.trogonai.systemPrompt` carries the
    /// same content for clients whose SDK drops unknown request fields.
    /// Sending both is rejected rather than silently preferring one.
    ///
    /// # Errors
    ///
    /// Returns [`ClientSystemPromptError`] for every way the params or the
    /// prompt they describe fail validation.
    pub fn parse(params: Option<&Value>) -> Result<Option<Self>, ClientSystemPromptError> {
        let Some(params) = params else {
            return Ok(None);
        };
        let object = params.as_object().ok_or(ClientSystemPromptError::InvalidParams)?;

        let standard = object.get("systemPrompt");
        let extension = crate::wire::trogonai::meta_field(Some(params), "systemPrompt");
        if standard.is_some() && extension.is_some() {
            return Err(ClientSystemPromptError::DuplicateSystemPrompt);
        }
        let blocks = standard.or(extension);

        if let Some(mode) = object.get("systemPromptMode") {
            if blocks.is_none() {
                return Err(ClientSystemPromptError::SystemPromptModeWithoutPrompt);
            }
            if mode.as_str() != Some("append") {
                return Err(ClientSystemPromptError::UnsupportedSystemPromptMode);
            }
        }

        let Some(blocks) = blocks else {
            return Ok(None);
        };
        join_text_blocks(blocks).map(|text| Some(Self(text)))
    }

    /// The prompt text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Stores the prompt with its session so load and resume restore it.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the session's managed children cannot
    /// be reached or written.
    pub async fn persist(&self, capability: &mut SessionChildCapability) -> Result<(), ChildStoreError> {
        let name = ManagedName::new(FILE_NAME).expect("a valid managed name");
        capability
            .atomic_replace(ManagedChildKind::ClientContext, &name, self.0.as_bytes())
            .await?;
        Ok(())
    }

    /// Restores the prompt persisted with a session, or `None` when it has
    /// none.
    ///
    /// # Errors
    ///
    /// Returns [`ClientSystemPromptLoadError`] when the session's managed
    /// children cannot be reached, or what was stored is not valid prompt
    /// text.
    pub async fn load(capability: &mut SessionChildCapability) -> Result<Option<Self>, ClientSystemPromptLoadError> {
        let name = ManagedName::new(FILE_NAME).expect("a valid managed name");
        let file = match capability
            .open_file_read_only(ManagedChildKind::ClientContext, &name)
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // The reader rejects a file that reaches its limit, so allow one byte
        // more to accept a prompt of exactly `MAX_BYTES`.
        let bytes = file.read_to_end(MAX_BYTES + 1).await?;
        let text = String::from_utf8(bytes).map_err(|_| ClientSystemPromptLoadError::InvalidSystemPromptText)?;
        if text.is_empty() || text.contains('\0') {
            return Err(ClientSystemPromptLoadError::InvalidSystemPromptText);
        }
        Ok(Some(Self(text)))
    }

    /// Joins host instructions with the client prompt for the system slot,
    /// after the runtime's own instructions. `None` or an absent prompt leaves
    /// `host_instructions` untouched.
    #[must_use]
    pub fn compose(host_instructions: &str, client_prompt: Option<&Self>) -> String {
        let Some(client_prompt) = client_prompt else {
            return host_instructions.to_owned();
        };
        let separator = if host_instructions.is_empty() { "" } else { "\n\n" };
        format!(
            "{host_instructions}{separator}<client_instructions>\n{}\n</client_instructions>",
            client_prompt.0
        )
    }
}

fn join_text_blocks(blocks: &Value) -> Result<String, ClientSystemPromptError> {
    let blocks = blocks.as_array().ok_or(ClientSystemPromptError::InvalidSystemPrompt)?;
    if blocks.is_empty() {
        return Err(ClientSystemPromptError::EmptySystemPrompt);
    }
    let mut text = String::new();
    for (index, block) in blocks.iter().enumerate() {
        let object = block
            .as_object()
            .ok_or(ClientSystemPromptError::UnsupportedSystemPromptBlock)?;
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ClientSystemPromptError::UnsupportedSystemPromptBlock)?;
        let value = object
            .get("text")
            .and_then(Value::as_str)
            .ok_or(ClientSystemPromptError::UnsupportedSystemPromptBlock)?;
        if kind != "text" {
            return Err(ClientSystemPromptError::UnsupportedSystemPromptBlock);
        }
        let separator_len = if index == 0 { 0 } else { BLOCK_SEPARATOR.len() };
        if value.len() + separator_len > MAX_BYTES.saturating_sub(text.len()) {
            return Err(ClientSystemPromptError::SystemPromptTooLarge);
        }
        if index > 0 {
            text.push_str(BLOCK_SEPARATOR);
        }
        text.push_str(value);
    }
    if text.trim().is_empty() {
        return Err(ClientSystemPromptError::BlankSystemPrompt);
    }
    if text.contains('\0') {
        return Err(ClientSystemPromptError::InvalidSystemPromptText);
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
