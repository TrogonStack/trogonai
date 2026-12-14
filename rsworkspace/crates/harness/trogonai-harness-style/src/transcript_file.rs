//! The conversation kept as a file the model may read and rewrite between calls.
//!
//! After every answered call the whole conversation, the messages sent and the
//! reply, is written to the session's transcript file. Before the next call the
//! file is read again: when it changed, the edited copy becomes the base of the
//! request, followed by whatever the turn produced since it was written. A copy
//! that does not parse is left out and the model is told why. A freshly loaded
//! edit the provider refuses is replaced by the last accepted transcript, on
//! disk and in the request. A later call that only carries that accepted
//! transcript is not restored when the provider refuses it.

#[cfg(test)]
mod refusal_tests;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use trogonai_harness_agent::model_call_hook::{
    CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport, ModelStepReport,
};
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_host::FileSystem;
use trogonai_harness_types::Message;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

use crate::meter::{Meter, StepMeter};
use crate::session_files::SessionFiles;

/// A [`ModelCallHook`] that keeps the conversation in an editable file and
/// meters every call.
pub struct TranscriptFile {
    files: Arc<dyn FileSystem>,
    paths: SessionFiles,
    state: Mutex<State>,
}

struct State {
    exported: Option<Exported>,
    meter: Meter,
    steps: StepMeter,
    /// Whether this call loaded an edit that has not yet been accepted or restored.
    pending_edit: bool,
}

/// The conversation as it was last written out.
#[derive(Clone)]
struct Exported {
    conversation: Vec<Message>,
    /// What the file was given, absent when writing it failed.
    bytes: Option<Vec<u8>>,
    /// Whether the call it came from carried messages the turn did not lay out.
    replaced: bool,
}

/// Why an edited transcript could not be used.
enum Unusable {
    Malformed(serde_json::Error),
    Empty,
}

impl TranscriptFile {
    /// A transcript kept at `paths`, through `files`.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>, paths: SessionFiles) -> Self {
        Self {
            files,
            paths,
            state: Mutex::new(State {
                exported: None,
                meter: Meter::new(),
                steps: StepMeter::new(),
                pending_edit: false,
            }),
        }
    }

    /// Where the transcript and its log live.
    #[must_use]
    pub const fn paths(&self) -> &SessionFiles {
        &self.paths
    }

    fn exported(&self) -> Option<Exported> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .exported
            .clone()
    }

    fn set_pending_edit(&self, pending: bool) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).pending_edit = pending;
    }

    fn take_pending_edit(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = state.pending_edit;
        state.pending_edit = false;
        pending
    }

    async fn export(&self, conversation: &[Message]) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec_pretty(conversation).map_err(|error| error.to_string())?;
        if let Some(parent) = self.paths.transcript().parent() {
            self.files
                .create_dir_all(parent)
                .await
                .map_err(|error| error.to_string())?;
        }
        self.files
            .write(self.paths.transcript(), &bytes)
            .await
            .map_err(|error| error.to_string())?;
        Ok(bytes)
    }

    fn unreadable_note(&self, unusable: &Unusable) -> String {
        let path = self.paths.transcript().display();
        let reason = match unusable {
            Unusable::Malformed(error) => error.to_string(),
            Unusable::Empty => "it holds no messages".to_owned(),
        };
        format!(
            "The transcript at {path} could not be used ({reason}), so this request was built without your edit. \
The file is rewritten with the conversation as sent once this call is answered."
        )
    }

    fn refusal_note(&self, error: &ProviderError, restored: bool) -> String {
        let path = self.paths.transcript().display();
        let file = if restored {
            format!("{path} holds it again")
        } else {
            format!("{path} could not be put back and still holds your edit")
        };
        format!(
            "The provider refused the request built from the edited transcript ({error}). \
The last accepted transcript is back in use, and {file}."
        )
    }
}

#[async_trait(?Send)]
impl ModelCallHook for TranscriptFile {
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        let _ = call;
        let Some(exported) = self.exported() else {
            return CallMessages::Keep;
        };
        let Some(added) = since_last_reply(assembled) else {
            return CallMessages::Keep;
        };
        let on_disk = self.files.read(self.paths.transcript()).await.ok();
        let edited = match (on_disk, exported.bytes.as_ref()) {
            (Some(on_disk), Some(written)) if on_disk != *written => Some(on_disk),
            _ => None,
        };
        let Some(edited) = edited else {
            self.set_pending_edit(false);
            return if exported.replaced {
                CallMessages::Replace(carried_forward(exported.conversation, added, assembled))
            } else {
                CallMessages::Keep
            };
        };
        match parse(&edited) {
            Ok(conversation) => {
                self.set_pending_edit(true);
                CallMessages::Replace(carried_forward(conversation, added, assembled))
            }
            Err(unusable) => {
                self.set_pending_edit(false);
                let base = if exported.replaced {
                    carried_forward(exported.conversation, added, assembled)
                } else {
                    assembled.to_vec()
                };
                CallMessages::Replace(with_note(base, &self.unreadable_note(&unusable)))
            }
        }
    }

    async fn rejected(&self, call: ModelCallIndex, error: &ProviderError) -> Option<String> {
        let _ = call;
        if !self.take_pending_edit() {
            return None;
        }
        let exported = self.exported()?;
        let restored = match exported.bytes.as_ref() {
            Some(bytes) => self.files.write(self.paths.transcript(), bytes).await.is_ok(),
            None => false,
        };
        Some(self.refusal_note(error, restored))
    }

    async fn after_call(&self, report: &ModelCallReport<'_>) -> Option<String> {
        let mut conversation = report.sent.to_vec();
        conversation.push(Message::Assistant {
            content: report.reply.content.clone(),
            tool_calls: report.reply.tool_calls.clone(),
            provider_replay: None,
            standalone_response: report.reply.tool_calls.is_empty(),
        });
        let written = self.export(&conversation).await;
        let line = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.steps.note_start(report.started_at);
            let line = state.meter.record(&report.usage, report.elapsed);
            state.exported = Some(Exported {
                conversation,
                bytes: written.as_ref().ok().cloned(),
                replaced: report.replaced,
            });
            state.pending_edit = false;
            line
        };
        let shown = match written {
            Ok(_) => line.to_string(),
            Err(error) => format!("{line}; transcript not saved: {error}"),
        };
        let logged = format!("{shown}\n");
        if let Some(parent) = self.paths.log().parent() {
            let _ = self.files.create_dir_all(parent).await;
        }
        let _ = self.files.append(self.paths.log(), logged.as_bytes()).await;
        Some(shown)
    }

    async fn after_step(&self, report: &ModelStepReport<'_>) -> Option<String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let line = state.steps.record(
            &report.usage,
            report.context_window,
            report.started_at,
            report.completed_at,
        );
        Some(line.to_string())
    }
}

/// The messages the turn laid out after the last reply, or nothing when it holds no reply.
fn since_last_reply(assembled: &[Message]) -> Option<&[Message]> {
    let last_reply = assembled
        .iter()
        .rposition(|message| matches!(message, Message::Assistant { .. }))?;
    assembled.get(last_reply + 1..)
}

fn parse(bytes: &[u8]) -> Result<Vec<Message>, Unusable> {
    let conversation: Vec<Message> = serde_json::from_slice(bytes).map_err(Unusable::Malformed)?;
    if conversation.is_empty() {
        return Err(Unusable::Empty);
    }
    Ok(conversation)
}

/// `base` followed by `added`, with the turn's own copy of the last reply put back.
///
/// The transcript is written before the turn has kept the reply, so the copy on disk lacks
/// whatever the turn recorded with it: the provider's rendering for replay, and the shape the
/// turn gives a reply it keeps. When the two copies still say the same thing the turn's copy is
/// the one sent, so carrying the transcript forward sends exactly what the session would
/// replay from it after a reload.
fn carried_forward(mut base: Vec<Message>, added: &[Message], assembled: &[Message]) -> Vec<Message> {
    let turn_reply = assembled
        .iter()
        .rev()
        .find(|message| matches!(message, Message::Assistant { .. }));
    let base_reply = base
        .iter_mut()
        .rev()
        .find(|message| matches!(message, Message::Assistant { .. }));
    if let (Some(turn_reply), Some(base_reply)) = (turn_reply, base_reply)
        && says_the_same(base_reply, turn_reply)
    {
        base_reply.clone_from(turn_reply);
    }
    base.extend_from_slice(added);
    base
}

/// Whether the turn's copy of a reply says what the transcript's copy says: the same calls, in
/// order, and the same text, unless the turn kept the reply without its text.
fn says_the_same(written: &Message, kept: &Message) -> bool {
    let (
        Message::Assistant {
            content: written_content,
            tool_calls: written_calls,
            ..
        },
        Message::Assistant {
            content, tool_calls, ..
        },
    ) = (written, kept)
    else {
        return false;
    };
    (content.is_none() || content == written_content)
        && written_calls.len() == tool_calls.len()
        && written_calls
            .iter()
            .zip(tool_calls)
            .all(|(written, kept)| written.id == kept.id && written.name == kept.name)
}

/// `messages` with `text` added as runtime guidance after the last reply.
///
/// The note rides on the last tool result or prompt after the reply, the way the turn places
/// its own notes, and becomes a message of its own when there is neither.
fn with_note(mut messages: Vec<Message>, text: &str) -> Vec<Message> {
    let rendered = ContextNote {
        kind: ContextNoteKind::RuntimeGuidance,
        sources: Vec::new(),
        text: text.to_owned(),
    }
    .render();
    let after_reply = messages
        .iter()
        .rposition(|message| matches!(message, Message::Assistant { .. }))
        .map_or(0, |index| index + 1);
    let carrier = messages.get_mut(after_reply..).and_then(|tail| {
        tail.iter_mut()
            .rev()
            .find(|message| matches!(message, Message::ToolResult { .. } | Message::User { .. }))
    });
    match carrier {
        Some(Message::ToolResult { content, .. } | Message::User { content, .. }) => {
            content.push_str("\n\n");
            content.push_str(&rendered);
        }
        _ => messages.push(Message::user(rendered)),
    }
    messages
}
