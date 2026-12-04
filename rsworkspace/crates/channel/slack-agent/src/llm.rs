use async_nats::Client as NatsClient;
use futures::StreamExt;
use llm_types::{LlmMessage, LlmPromptRequest, LlmStreamChunk, json_object};
use tokio::sync::mpsc;

use crate::memory::ConversationMessage;

/// NATS-based LLM client.
///
/// Publishes `LlmPromptRequest` to the pre-configured NATS subject
/// (e.g. `llm.request.prompt.anthropic`) and streams `LlmStreamChunk`
/// responses back through a NATS inbox.
#[derive(Clone)]
pub struct LlmNatsClient {
    pub nats: NatsClient,
    /// NATS subject to publish requests to (already account-namespaced).
    pub subject: String,
    pub model: String,
    pub max_tokens: u32,
    pub system_prompt: Option<String>,
}

impl LlmNatsClient {
    pub fn new(
        nats: NatsClient,
        subject: String,
        model: String,
        max_tokens: u32,
        system_prompt: Option<String>,
    ) -> Self {
        Self {
            nats,
            subject,
            model,
            max_tokens,
            system_prompt,
        }
    }

    /// Return a derived client with per-user overrides applied.
    /// Fields not overridden keep their value from `self`.
    pub fn with_overrides(&self, model: Option<String>, system_prompt: Option<Option<String>>) -> Self {
        Self {
            nats: self.nats.clone(),
            subject: self.subject.clone(),
            model: model.unwrap_or_else(|| self.model.clone()),
            max_tokens: self.max_tokens,
            system_prompt: match system_prompt {
                Some(p) => p,
                None => self.system_prompt.clone(),
            },
        }
    }

    /// Stream a response from the configured LLM worker.
    ///
    /// Returns `(rx, handle)` where `rx` receives text deltas as they arrive
    /// and `handle` resolves to the full accumulated text (or an error).
    pub async fn stream_response(
        &self,
        messages: Vec<ConversationMessage>,
    ) -> Result<(mpsc::Receiver<String>, tokio::task::JoinHandle<Result<String, String>>), String> {
        // Create a unique inbox for this request's streaming chunks.
        let inbox = self.nats.new_inbox();

        // Subscribe before publishing so no chunks are missed.
        let mut sub = self
            .nats
            .subscribe(inbox.clone())
            .await
            .map_err(|e| format!("NATS subscribe failed: {e}"))?;

        // Convert memory messages → LlmMessage (provider-agnostic format).
        let llm_messages: Vec<LlmMessage> = messages.iter().map(llm_message_from).collect();

        let req = LlmPromptRequest {
            messages: llm_messages,
            system: self.system_prompt.clone(),
            model: Some(self.model.clone()),
            max_tokens: self.max_tokens,
            stream_inbox: inbox,
        };

        let payload = serde_json::to_vec(&req).map_err(|e| format!("serialize: {e}"))?;

        self.nats
            .publish(self.subject.clone(), payload.into())
            .await
            .map_err(|e| format!("NATS publish failed: {e}"))?;

        let (tx, rx) = mpsc::channel::<String>(256);

        let handle = tokio::spawn(async move {
            let mut accumulated = String::new();

            while let Some(msg) = sub.next().await {
                match serde_json::from_slice::<LlmStreamChunk>(&msg.payload) {
                    Ok(chunk) => {
                        if let Some(err) = chunk.error {
                            return Err(format!("LLM worker error: {err}"));
                        }
                        if !chunk.text.is_empty() {
                            accumulated.push_str(&chunk.text);
                            let _ = tx.send(chunk.text).await;
                        }
                        if chunk.done {
                            return Ok(chunk.full_text.unwrap_or(accumulated));
                        }
                    }
                    Err(e) => {
                        return Err(format!("Failed to deserialize LlmStreamChunk: {e}"));
                    }
                }
            }

            // Subscription closed before done=true.
            Ok(accumulated)
        });

        Ok((rx, handle))
    }
}

/// Convert a `ConversationMessage` to the `LlmMessage` wire format.
///
/// Text-only messages use a plain JSON string for `content`.
/// Multimodal messages (with images) use an array of content blocks,
/// with images placed before the text (Anthropic API convention).
fn llm_message_from(msg: &ConversationMessage) -> LlmMessage {
    let content = if msg.images.is_empty() {
        serde_json::Value::String(msg.content.clone())
    } else {
        let mut blocks: Vec<serde_json::Value> = msg
            .images
            .iter()
            .map(|img| {
                json_object([
                    ("type", serde_json::Value::String("image".to_string())),
                    (
                        "source",
                        json_object([
                            ("type", serde_json::Value::String("base64".to_string())),
                            ("media_type", serde_json::Value::String(img.media_type.clone())),
                            ("data", serde_json::Value::String(img.base64.clone())),
                        ]),
                    ),
                ])
            })
            .collect();
        if !msg.content.is_empty() {
            blocks.push(json_object([
                ("type", serde_json::Value::String("text".to_string())),
                ("text", serde_json::Value::String(msg.content.clone())),
            ]));
        }
        serde_json::Value::Array(blocks)
    };
    LlmMessage {
        role: msg.role.clone(),
        content,
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
