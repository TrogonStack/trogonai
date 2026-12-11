//! The conversation a model-call hook replaced, kept in the session's log.
//!
//! A hook such as FreeHand's transcript file can send a call a conversation
//! the session's own turns would not lay out. Once the provider answers that
//! call, [`SessionTranscripts`] stores the conversation beside the session,
//! named and pinned by its digest, and appends a `TranscriptAdopted` event
//! that points at it through the log's ordinary commit. A turn that starts
//! later, in this run or after the session is loaded again, reads the last one
//! back, so its calls are built from what the model was sent and what the
//! session recorded after it.
//!
//! Only a session with a writable native log keeps one: nothing else has a
//! place beside its log to put the content.

mod constants;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use async_trait::async_trait;
use trogonai_harness_agent::model_call_hook::{AdoptedTranscript, AdoptedTranscripts, TranscriptAdoptionError};
use trogonai_harness_agent::runtime_deps::SessionWriterLostError;
use trogonai_harness_host::{CancelToken, trace_log};
use trogonai_harness_session::adopted_transcript::{load_adopted_transcript, store_adopted_transcript};
use trogonai_harness_session::event_log::Event;
use trogonai_harness_session::log::FailedTailDisposition;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_types::{Message, UnixMillis};

use crate::active_session::SessionLog;
use crate::server::ServerHost;

use constants::TRACE_SCOPE;

/// The transcripts one session adopted, kept in its writable log.
pub struct SessionTranscripts {
    log: SessionLog,
    host: Rc<ServerHost>,
}

impl SessionTranscripts {
    /// Keeps adopted transcripts in `log`, written the way `host` writes the
    /// session's other events.
    #[must_use]
    pub const fn new(log: SessionLog, host: Rc<ServerHost>) -> Self {
        Self { log, host }
    }

    async fn read_back(&self, writable: &mut NativeWritableSession) -> Result<Option<AdoptedTranscript>, String> {
        let Some(record) = writable.state().adopted_transcript.current().cloned() else {
            return Ok(None);
        };
        let capability = writable.child_capability().map_err(|error| error.to_string())?;
        let content = load_adopted_transcript(capability, &record)
            .await
            .map_err(|error| error.to_string())?;
        let messages: Vec<Message> = serde_json::from_slice(&content).map_err(|error| error.to_string())?;
        Ok(Some(AdoptedTranscript {
            messages,
            replies: record.replies(),
        }))
    }

    async fn keep(
        &self,
        writable: &mut NativeWritableSession,
        transcript: &AdoptedTranscript,
    ) -> Result<(), TranscriptAdoptionError> {
        let content = serde_json::to_vec(&transcript.messages).map_err(|error| unsaved(&error))?;
        let capability = writable.child_capability().map_err(|error| unsaved(&error))?;
        let record = store_adopted_transcript(capability, &content, transcript.replies)
            .await
            .map_err(|error| unsaved(&error))?;
        let now = UnixMillis::from_system_time(self.host.clock.now())
            .ok_or_else(|| TranscriptAdoptionError::Unsaved("the clock is before 1970".to_owned()))?;
        let cancel = CancelToken::new();
        let mut session_host = self.host.session_host();
        session_host.cancel = &cancel;
        writable
            .append_event(
                Event::TranscriptAdopted(Box::new(record)),
                now,
                FailedTailDisposition::RetryExpectedTail,
                &self.host.log_options,
                &session_host,
            )
            .await
            .map_err(|error| unsaved(&error))?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl AdoptedTranscripts for SessionTranscripts {
    async fn latest(&self) -> Option<AdoptedTranscript> {
        let mut log = self.log.lock().await;
        let writable = log.as_mut()?;
        match self.read_back(writable).await {
            Ok(transcript) => transcript,
            Err(error) => {
                trace_log!(
                    self.host.tracer,
                    TRACE_SCOPE,
                    "adopted transcript not read back err={error}"
                );
                None
            }
        }
    }

    async fn adopt(&self, transcript: &AdoptedTranscript) -> Result<(), TranscriptAdoptionError> {
        let mut log = self.log.lock().await;
        let Some(writable) = log.as_mut() else {
            return Err(TranscriptAdoptionError::Unsaved("the session keeps no log".to_owned()));
        };
        writable
            .confirm_writer()
            .await
            .map_err(|error| lost_or_unsaved(&error))?;
        let kept = self.keep(writable, transcript).await;
        if kept.is_err() {
            // A write that failed because the session stopped being this
            // run's must stop the turn, not just go unsaid.
            writable
                .confirm_writer()
                .await
                .map_err(|error| lost_or_unsaved(&error))?;
        }
        kept
    }
}

fn lost_or_unsaved(error: &trogonai_harness_session::loaded_writable::LoadedWritableError) -> TranscriptAdoptionError {
    SessionWriterLostError::of(error).map_or_else(|| unsaved(error), TranscriptAdoptionError::WriterLost)
}

fn unsaved(error: &impl std::fmt::Display) -> TranscriptAdoptionError {
    TranscriptAdoptionError::Unsaved(error.to_string())
}
