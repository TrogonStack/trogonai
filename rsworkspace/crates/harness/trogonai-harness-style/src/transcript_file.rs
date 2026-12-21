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

mod constants;
mod notes;
#[cfg(test)]
mod refusal_tests;
mod repair;
mod responses;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use trogonai_harness_agent::model_call_hook::{
    CallMessages, ModelCallHook, ModelCallIndex, ModelCallReport, ModelStepReport,
};
use trogonai_harness_contracts::{ProviderError, VerifiedAttachments};
use trogonai_harness_host::FileSystem;
use trogonai_harness_types::Message;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

use crate::meter::{Meter, StepMeter};
use crate::session_files::SessionFiles;

/// A [`ModelCallHook`] that keeps the conversation in an editable file and
/// meters every call.
pub struct TranscriptFile {
    response_notes: bool,
    files: Arc<dyn FileSystem>,
    paths: SessionFiles,
    state: Mutex<State>,
    status_elapsed: fn(std::time::Duration) -> std::time::Duration,
}

struct State {
    exported: Option<Exported>,
    meter: Meter,
    steps: StepMeter,
    /// Imported data has the same lifetime as the edit that introduced it.
    pending_edit: Option<responses::Imported>,
    refusal_status: Option<String>,
    accepted: responses::Imported,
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
    Unsupported,
}

impl TranscriptFile {
    /// A transcript kept at `paths`, through `files`.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>, paths: SessionFiles) -> Self {
        Self {
            files,
            paths,
            response_notes: false,
            status_elapsed: std::convert::identity,
            state: Mutex::new(State {
                exported: None,
                meter: Meter::new(),
                steps: StepMeter::new(),
                pending_edit: None,
                refusal_status: None,
                accepted: responses::Imported::default(),
            }),
        }
    }

    /// Select the elapsed time shown to the model for each completed step.
    /// Deadlines, the host meter and journal timestamps use their original clocks.
    #[must_use]
    pub const fn with_status_elapsed(mut self, elapsed: fn(std::time::Duration) -> std::time::Duration) -> Self {
        self.status_elapsed = elapsed;
        self
    }

    /// Show runtime notices as separate items before the step status.
    #[must_use]
    pub const fn with_response_notes(mut self) -> Self {
        self.response_notes = true;
        self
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

    fn set_pending_edit(&self, imported: Option<responses::Imported>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.refusal_status = None;
        std::mem::replace(&mut state.pending_edit, imported).is_some()
    }

    async fn export(&self, conversation: &[Message]) -> Result<Vec<u8>, String> {
        let mut exported = std::borrow::Cow::Borrowed(conversation);
        // The editable copy carries no authority. Only the in-memory version
        // keeps typed messages, so an imported copy stays a user message.
        if self.response_notes
            && conversation
                .iter()
                .any(|message| matches!(message, Message::ContextNote { .. }))
        {
            for message in exported.to_mut() {
                if let Message::ContextNote { note } = message {
                    *message = Message::user(note.render());
                }
            }
        }
        let bytes = serde_json::to_vec_pretty(&exported).map_err(|error| error.to_string())?;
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
            Unusable::Unsupported => "unsupported Responses item or invalid inline image".to_owned(),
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
    fn typed_statuses(&self) -> bool {
        self.response_notes
    }

    fn cutoff_notice(&self) -> Option<&'static str> {
        self.response_notes
            .then_some(r#"[harness] the model response was cut off: {"reason": "max_output_tokens"}"#)
    }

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
            self.set_pending_edit(None);
            return if exported.replaced {
                CallMessages::Replace(carried_forward(exported.conversation, added, assembled))
            } else {
                CallMessages::Keep
            };
        };
        match parse(&edited, assembled, &exported.conversation) {
            Ok(edit) => {
                self.set_pending_edit(Some(edit.imported));
                let mut messages = carried_forward(edit.messages, added, assembled);
                if self.response_notes && added.iter().any(|m| matches!(m, Message::ToolResult { .. })) {
                    notes::loaded(&exported.conversation, &mut messages);
                }
                CallMessages::Replace(messages)
            }
            Err(unusable) => {
                self.set_pending_edit(None);
                let base = if exported.replaced {
                    carried_forward(exported.conversation, added, assembled)
                } else {
                    assembled.to_vec()
                };
                if self.response_notes {
                    let mut messages = base;
                    notes::unreadable(&edited, &unusable, &mut messages);
                    return CallMessages::Replace(messages);
                }
                CallMessages::Replace(with_note(base, &self.unreadable_note(&unusable)))
            }
        }
    }

    async fn rejected(&self, call: ModelCallIndex, error: &ProviderError) -> Option<String> {
        let _ = call;
        if !self.set_pending_edit(None) {
            return None;
        }
        let exported = self.exported()?;
        let restored = match exported.bytes.as_ref() {
            Some(bytes) => self.files.write(self.paths.transcript(), bytes).await.is_ok(),
            None => false,
        };
        if self.response_notes
            && restored
            && let Some(note) = notes::refusal(error)
        {
            self.state.lock().unwrap_or_else(PoisonError::into_inner).refusal_status = Some(note.clone());
            return Some(note);
        }
        Some(self.refusal_note(error, restored))
    }

    fn restored_messages(&self, sent: &[Message], note: &str) -> Option<Vec<Message>> {
        let mut restored = self.exported()?.conversation;
        // FreeHand checkpoints the request before the reply whose tools edited
        // the transcript. Leave that reply and its results in the execution
        // journal, but do not replay them on a retry of the prior request.
        let Message::Assistant { tool_calls, .. } = restored.pop()? else {
            return None;
        };
        if tool_calls.is_empty() {
            return None;
        }
        let result = sent.iter().rposition(|message| {
            matches!(message, Message::ToolResult {tool_call_id, ..}
            if tool_calls.iter().any(|call| call.id == *tool_call_id))
        })?;
        if let Some(trusted) = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refusal_status
            .take()
            && trusted == note
        {
            restored.push(notes::status(trusted));
            return Some(restored);
        }
        if !self.response_notes {
            restored.extend_from_slice(sent.get(result + 1..)?);
        }
        restored.push(Message::user(note));
        Some(restored)
    }

    fn imported_calls(&self, messages: &[Message]) -> Vec<trogonai_harness_types::ToolCallId> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let imported = state.pending_edit.as_ref().unwrap_or(&state.accepted);
        imported
            .calls
            .iter()
            .filter(|call| messages.iter().any(|m| m.tool_calls().contains(call)))
            .map(|call| call.id.clone())
            .collect()
    }

    fn verified_images(&self, messages: &[Message]) -> VerifiedAttachments {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut held = state.accepted.images.clone();
        if let Some(imported) = &state.pending_edit {
            held.absorb(imported.images.clone());
        }
        held.retain(|attachment| responses::referenced(messages, attachment));
        held
    }

    fn repair(&self, error: &ProviderError, sent: &[Message]) -> Option<Vec<Message>> {
        repair::correct(error, sent, self.response_notes)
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
            if self.response_notes
                && report.reply.tool_calls.is_empty()
                && report
                    .reply
                    .content
                    .as_deref()
                    .is_none_or(|text| text.trim().is_empty())
                && report.reply.disposition() == trogonai_harness_types::completion::Disposition::Completed
            {
                // An empty completion is charged but leaves no visible status.
                let _ = state
                    .steps
                    .record(&report.usage, None, report.started_at, report.started_at);
            }
            let line = state.meter.record(&report.usage, report.elapsed);
            if let Some(imported) = state.pending_edit.take() {
                state.accepted.calls = imported.calls;
                state.accepted.images.absorb(imported.images);
            }
            state
                .accepted
                .calls
                .retain(|call| report.sent.iter().any(|m| m.tool_calls().contains(call)));
            state
                .accepted
                .images
                .retain(|attachment| responses::referenced(report.sent, attachment));
            state.exported = Some(Exported {
                conversation,
                bytes: written.as_ref().ok().cloned(),
                replaced: report.replaced,
            });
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
        let mut line = state.steps.record(
            &report.usage,
            report.context_window,
            report.started_at,
            report.completed_at,
        );
        line.elapsed = (self.status_elapsed)(line.elapsed);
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

fn parse(bytes: &[u8], assembled: &[Message], exported: &[Message]) -> Result<responses::Edit, Unusable> {
    let items: Vec<serde_json::Value> = serde_json::from_slice(bytes).map_err(Unusable::Malformed)?;
    if items.is_empty() {
        return Err(Unusable::Empty);
    }
    if !std::str::from_utf8(bytes).is_ok_and(trogonai_harness_types::json::is_strict_document) {
        return Err(Unusable::Unsupported);
    }
    if items.iter().any(|item| item.get("type").is_some()) {
        return responses::Edit::read(&items, assembled).ok_or(Unusable::Unsupported);
    }
    let messages = items
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<Message>, _>>()
        .map_err(Unusable::Malformed)?;
    // Preserve the host's instruction lane. Native edits may keep its
    // original prefix or omit it, but never add or change instructions.
    let prefix = assembled
        .iter()
        .take_while(|m| matches!(m, Message::System { .. }))
        .count();
    let trusted = &assembled[..prefix];
    let body = messages.strip_prefix(trusted).unwrap_or(&messages);
    if !body.iter().all(|m| editable(m, exported)) {
        return Err(Unusable::Unsupported);
    }
    let mut conversation = trusted.to_vec();
    conversation.extend_from_slice(body);
    Ok(responses::Edit::native(conversation))
}

/// The native format also contains host-only data. Only allow those records
/// when they appeared in the last export. Locally requested tools in history
/// are descriptive and never dispatched from this file.
fn editable(message: &Message, exported: &[Message]) -> bool {
    match message {
        Message::System { .. } | Message::ContextNote { .. } => false,
        Message::User { images, .. } if images.is_empty() => true,
        Message::Assistant {
            provider_replay: None,
            tool_calls,
            ..
        } if tool_calls
            .iter()
            .all(|call| matches!(call.provenance, trogonai_harness_types::Provenance::Local)) =>
        {
            true
        }
        Message::ToolResult { memory: None, .. } => true,
        _ => exported.contains(message),
    }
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
    if let Some(turn_reply) = turn_reply {
        if let Some(base_reply) = base_reply.filter(|reply| says_the_same(reply, turn_reply)) {
            base_reply.clone_from(turn_reply);
        } else if let Message::Assistant { tool_calls, .. } = turn_reply
            && added.iter().any(|item| {
                matches!(item, Message::ToolResult {tool_call_id, ..}
                if tool_calls.iter().any(|call| call.id == *tool_call_id))
            })
        {
            // A bare Responses edit replaces the prefix. The live reply must
            // still precede the results that arrived after the file was saved.
            base.push(turn_reply.clone());
        }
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
