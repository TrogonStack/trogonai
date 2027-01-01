//! Only the production call ledger can publish an accepted replacement.

use std::cell::RefCell;

use async_trait::async_trait;
use trogonai_harness_acp::wasm_sessions::StoreError;
use trogonai_harness_agent::model_call_hook::{
    AdoptedTranscript, AdoptedTranscripts, TranscriptAdoptionError,
};
use trogonai_harness_session::adopted_transcript::AdoptedTranscriptRecord;
use trogonai_harness_types::{ContentHash, Message};

#[derive(Default)]
pub(super) struct Accepted(RefCell<Option<AdoptedTranscript>>);

impl Accepted {
    pub(super) fn restore(
        record: Option<&AdoptedTranscriptRecord>,
        content: Option<&str>,
    ) -> Result<Self, StoreError> {
        let latest = match (record, content) {
            (None, None) => None,
            (Some(record), Some(content)) if record.pins(content.as_bytes()) => {
                let transcript = AdoptedTranscript {
                    messages: serde_json::from_str(content)
                        .map_err(|_| StoreError::InvalidDurableState)?,
                    replies: record.replies(),
                };
                validate(&transcript)?;
                Some(transcript)
            }
            _ => return Err(StoreError::InvalidDurableState),
        };
        Ok(Self(RefCell::new(latest)))
    }

    pub(super) fn snapshot(&self) -> Result<Option<(AdoptedTranscriptRecord, String)>, StoreError> {
        let held = self.0.borrow();
        let Some(transcript) = held.as_ref() else {
            return Ok(None);
        };
        let content =
            serde_json::to_string(&transcript.messages).map_err(|_| StoreError::Malformed)?;
        let digest = ContentHash::of(content.as_bytes());
        let record = AdoptedTranscriptRecord::new(
            digest.to_string(),
            u64::try_from(content.len()).map_err(|_| StoreError::TooLarge)?,
            digest,
            transcript.replies,
        )
        .map_err(|_| StoreError::InvalidDurableState)?;
        Ok(Some((record, content)))
    }
}

fn validate(transcript: &AdoptedTranscript) -> Result<(), StoreError> {
    if !matches!(transcript.messages.last(), Some(Message::Assistant { .. }))
        || transcript.messages.iter().any(|message| match message {
            Message::ContextNote { .. }
            | Message::ContextSnapshot { .. }
            | Message::ExternalObservation { .. } => true,
            Message::User { images, .. } => !images.is_empty(),
            Message::ToolResult { memory, .. } => {
                memory.as_ref().is_some_and(|m| !m.images().is_empty())
            }
            _ => false,
        })
    {
        return Err(StoreError::InvalidDurableState);
    }
    Ok(())
}

#[async_trait(?Send)]
impl AdoptedTranscripts for Accepted {
    async fn latest(&self) -> Option<AdoptedTranscript> {
        self.0.borrow().clone()
    }

    async fn adopt(&self, transcript: &AdoptedTranscript) -> Result<(), TranscriptAdoptionError> {
        validate(transcript)
            .map_err(|error| TranscriptAdoptionError::Unsaved(error.to_string()))?;
        *self.0.borrow_mut() = Some(transcript.clone());
        Ok(())
    }
}
