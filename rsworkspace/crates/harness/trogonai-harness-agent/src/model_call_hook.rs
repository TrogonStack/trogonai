//! What a host may do around each model call a turn makes.
//!
//! A turn asks the model once per step, and again whenever an attempt is retried. A host that
//! keeps its own account of the conversation, or meters what each call costs, needs to see every
//! one of those calls rather than the turn as a whole, so the hook here is asked around each of
//! them. A host that wants the model to see a status after a completed step is asked again once
//! that step's tools have run, or once a final answer has been kept.
//!
//! A hook that replaces what a call carries changes what the model was shown, which the turns a
//! session commits never say. A host that can keep it is handed each replacement the provider
//! accepted through [`AdoptedTranscripts`], and the next turn, in this process or after a reload,
//! starts from the latest one kept plus everything the session added after its reply.

#[cfg(test)]
mod tests;

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use trogonai_harness_contracts::{ProviderError, VerifiedAttachments};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::context_projection::project_context_notes;
use trogonai_harness_types::{Message, ModelId, ProviderUsage, StepId};

use crate::prompt_context::GatewayRequestMessages;
use crate::runtime_deps::SessionWriterLostError;

/// Which model call of a turn is being made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCallIndex {
    /// The turn the call belongs to.
    pub turn: NonZeroU64,
    /// The step of that turn the call answers.
    pub step: StepId,
    /// Where the call falls among every request the turn has sent, retries included, counting
    /// from one. A request stopped before it went out was never sent, so the next one keeps its
    /// number.
    pub call: NonZeroU64,
    /// Which request of this step's call it is, so a retry reads as the same call asked again.
    pub attempt: NonZeroU32,
}

/// What a call goes out with.
#[derive(Debug, Clone, PartialEq)]
pub enum CallMessages {
    /// Stop before dispatch and end the turn under its step-limit policy.
    /// A cancellation requested while the hook ran takes precedence.
    Abort,
    /// The messages the turn laid out.
    Keep,
    /// These messages instead.
    ///
    /// They go through the same request preparation as the turn's own, so a plain list of
    /// messages goes out as given. An empty list is ignored, because a request has to carry
    /// something.
    Replace(Vec<Message>),
}

/// What a completed step leaves for a host that accounts the conversation.
///
/// A step is complete once its call has been answered and, when the reply asked for tools,
/// those tools have run. A retry of the same call is not a new step.
#[derive(Debug, Clone, Copy)]
pub struct ModelStepReport<'a> {
    /// Which call answered the step.
    pub call: ModelCallIndex,
    /// The model it went to.
    pub model: &'a ModelId,
    /// What the provider said the call used.
    pub usage: ProviderUsage,
    /// The model's context window, when the catalog names one.
    pub context_window: Option<u32>,
    /// When the answered request went out.
    pub started_at: SystemTime,
    /// When the step completed, on the same host clock.
    pub completed_at: SystemTime,
}

/// What one answered call cost, and how long it took.
#[derive(Debug, Clone, Copy)]
pub struct ModelCallReport<'a> {
    /// Which call answered.
    pub call: ModelCallIndex,
    /// The model it went to.
    pub model: &'a ModelId,
    /// What the provider said the call used.
    pub usage: ProviderUsage,
    /// When the request went out.
    pub started_at: SystemTime,
    /// How long it took to settle.
    pub elapsed: Duration,
    /// Whether the call carried messages other than the ones the turn laid out.
    pub replaced: bool,
    /// The messages the request carried, as the turn prepared them.
    pub sent: &'a [Message],
    /// What came back.
    pub reply: &'a ProviderCompletion,
}

/// Something a host runs around each model call of a turn.
///
/// Every method has a default that changes nothing, so a hook implements only what it needs.
#[async_trait(?Send)]
pub trait ModelCallHook {
    /// Opt into receiving typed runtime statuses for edits and returning them
    /// separately from user content. The hook must reject imported note records.
    fn typed_statuses(&self) -> bool {
        false
    }

    /// A standalone runtime notice when generation reached the output limit.
    fn cutoff_notice(&self) -> Option<&'static str> {
        None
    }

    /// The hook a child turn may run. The default withholds every hook, so a
    /// session hook, a parent hook and a hosted approval stay off the child.
    fn child_hook(&self) -> Option<Arc<dyn ModelCallHook>> {
        None
    }

    /// Decides what this call goes out with, given the messages the turn laid out for it.
    ///
    /// The same call can be asked more than once when the turn lays its request out again
    /// before sending it, for example after shedding history.
    async fn before_call(&self, call: ModelCallIndex, assembled: &[Message]) -> CallMessages {
        let _ = (call, assembled);
        CallMessages::Keep
    }

    /// Hears that the provider refused a call that went out with a fresh replacement.
    ///
    /// A note sends the call once more with the last messages the provider accepted, and the
    /// note is added to what the turn carries forward. A replacement that only carries an
    /// already accepted transcript is not offered here. Nothing leaves the refusal to be
    /// handled as it would have been without the hook.
    async fn rejected(&self, call: ModelCallIndex, error: &ProviderError) -> Option<String> {
        let _ = (call, error);
        None
    }

    /// Identifies detached Responses calls from an explicitly imported transcript.
    /// Ordinary histories keep the strict requirement for paired results.
    fn imported_calls(&self, _messages: &[Message]) -> Vec<trogonai_harness_types::ToolCallId> {
        Vec::new()
    }

    /// Supplies verified bytes for attachments introduced by the hook. These still
    /// pass through the route's image limits and never override a host attachment.
    fn verified_images(&self, _messages: &[Message]) -> VerifiedAttachments {
        VerifiedAttachments::none()
    }

    /// Supplies the exact restored request when the file's accepted prefix differs
    /// from the journal. By default the ledger restores the prefix and adds the note.
    fn restored_messages(&self, _sent: &[Message], _note: &str) -> Option<Vec<Message>> {
        None
    }

    /// Corrects a specific provider validation error in carried history. This never
    /// executes a tool. An accepted correction replaces the old adopted transcript.
    fn repair(&self, _error: &ProviderError, _sent: &[Message]) -> Option<Vec<Message>> {
        None
    }

    /// Hears what an answered call cost, and may give a line for the host to show.
    async fn after_call(&self, report: &ModelCallReport<'_>) -> Option<String> {
        let _ = report;
        None
    }

    /// Observes the current turn suffix when the step settles, including tool
    /// results that will never reach another request on the last allowed step.
    fn completed_messages(&self, _messages: &[Message]) {}

    /// Hears that a step completed, after its tools when it asked for any.
    ///
    /// A note is added to what the turn carries forward, so the next request can show it. The
    /// default adds nothing, which leaves an ordinary request as it was laid out. A call that
    /// was retried, refused, or answered with nothing usable does not complete a step and is
    /// not reported here.
    async fn after_step(&self, report: &ModelStepReport<'_>) -> Option<String> {
        let _ = report;
        None
    }
}

/// A replaced request the provider accepted, as a session keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptedTranscript {
    /// What the request carried as the turn prepared it, followed by the reply it got.
    pub messages: Vec<Message>,
    /// Which reply of the turn's own layout that last message is, counting from one.
    ///
    /// A later layout holding the same reply at the same place picks the transcript up from
    /// there; one that does not, because history was compacted or shed, goes on without it.
    pub replies: NonZeroU64,
}

impl AdoptedTranscript {
    /// The request this transcript makes of a later layout: everything it carried before its
    /// reply, then the layout from that reply on.
    ///
    /// The layout's own copy of the reply is the one kept, because it carries what the turn
    /// recorded for replaying it. Answers with nothing when the layout no longer holds the reply
    /// where the transcript says it was.
    pub(crate) fn replay(&self, laid_out: &GatewayRequestMessages) -> Option<GatewayRequestMessages> {
        let (reply, carried) = self.messages.split_last()?;
        let nth = usize::try_from(self.replies.get().saturating_sub(1)).ok()?;
        let layout = laid_out.messages();
        let (anchor, kept) = layout
            .iter()
            .enumerate()
            .filter(|(_, message)| matches!(message, Message::Assistant { .. }))
            .nth(nth)?;
        if !same_reply(reply, kept) {
            return None;
        }
        if carried.iter().any(|item| matches!(item, Message::ContextNote { .. })) {
            return None;
        }
        let mut messages = carried.to_vec();
        // The adopted prefix carries no role authority. Only the live suffix
        // can contribute new typed statuses.
        messages.extend_from_slice(laid_out.with_typed_statuses().get(anchor..)?);
        let prompt = laid_out.current_user_message_index();
        let current = if prompt > anchor && prompt < layout.len() {
            carried.len() + (prompt - anchor)
        } else {
            layout
                .get(prompt)
                .and_then(|prompt| messages.iter().rposition(|message| message == prompt))
                .unwrap_or(usize::MAX)
        };
        Some(GatewayRequestMessages::adopted(messages, current).project_hook_statuses())
    }
}

/// Whether `laid` is the turn's copy of the reply `kept` holds.
///
/// The calls must be the same ones, in order. A copy the turn recorded without its text still
/// matches, because a reply that ended the provider's work is recorded that way.
fn same_reply(kept: &Message, laid: &Message) -> bool {
    let (
        Message::Assistant {
            content: kept_content,
            tool_calls: kept_calls,
            ..
        },
        Message::Assistant {
            content, tool_calls, ..
        },
    ) = (kept, laid)
    else {
        return false;
    };
    (content.is_none() || content == kept_content)
        && kept_calls.len() == tool_calls.len()
        && kept_calls.iter().zip(tool_calls).all(|(kept, laid)| {
            kept.id == laid.id
                && kept.wire_id() == laid.wire_id()
                && kept.name == laid.name
                && kept.arguments_json == laid.arguments_json
                && kept.provenance == laid.provenance
        })
}

/// The reply a call got, as an adopted transcript ends with it.
pub(crate) fn adopted_reply(reply: &ProviderCompletion) -> Message {
    Message::Assistant {
        content: reply.content.clone(),
        tool_calls: reply
            .tool_calls
            .iter()
            .cloned()
            .map(crate::lifecycle::replay_safe_call)
            .collect(),
        provider_replay: None,
        standalone_response: reply.tool_calls.is_empty(),
    }
}

/// Why an accepted replacement was not kept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TranscriptAdoptionError {
    /// The session is no longer this run's to write, so the turn stops.
    #[error(transparent)]
    WriterLost(#[from] SessionWriterLostError),
    /// It could not be kept, and the turn goes on without it.
    #[error("{0}")]
    Unsaved(String),
}

/// Where a session keeps the replacements the provider accepted.
#[async_trait(?Send)]
pub trait AdoptedTranscripts {
    /// The transcript the session adopted last, when it has one that can still be read.
    async fn latest(&self) -> Option<AdoptedTranscript>;

    /// Keeps `transcript` as the one the session adopted last.
    ///
    /// # Errors
    /// Returns [`TranscriptAdoptionError`] when it was not kept.
    async fn adopt(&self, transcript: &AdoptedTranscript) -> Result<(), TranscriptAdoptionError>;
}

/// What a turn remembers between its model calls on behalf of a [`ModelCallHook`].
///
/// It outlives the steps of the turn, because the call count and the last request the
/// provider accepted both span them.
#[derive(Debug, Default)]
pub struct ModelCallLedger {
    sent: u64,
    last_good: Option<AcceptedReplacement>,
    adopted: Option<AdoptedTranscript>,
    answered: Option<AnsweredStep>,
}

/// The call that answered the step now in progress.
#[derive(Debug, Clone)]
pub(crate) struct AnsweredStep {
    pub(crate) call: ModelCallIndex,
    pub(crate) model: ModelId,
    pub(crate) usage: ProviderUsage,
    pub(crate) context_window: Option<u32>,
    pub(crate) started_at: SystemTime,
}

/// A request that carried replaced messages and was answered.
#[derive(Debug)]
struct AcceptedReplacement {
    messages: Vec<Message>,
    current_user_message_index: usize,
    suffix: Vec<Message>,
}

impl ModelCallLedger {
    /// A ledger for a turn that starts from what the session adopted last.
    pub(crate) fn resuming(adopted: Option<AdoptedTranscript>) -> Self {
        Self {
            adopted,
            ..Self::default()
        }
    }

    /// A cut can move a different, byte-identical reply into the old anchor slot.
    pub(crate) fn history_changed(&mut self) {
        self.adopted = None;
        self.last_good = None;
    }

    fn replay(&mut self, assembled: &GatewayRequestMessages) -> Option<GatewayRequestMessages> {
        let replayed = self.adopted.as_ref()?.replay(assembled);
        // A later step can reuse an id or repeat the missing reply verbatim.
        if replayed.is_none() {
            self.history_changed();
        }
        replayed
    }

    /// Remembers that the session adopted `transcript`.
    pub(crate) fn adopted(&mut self, transcript: AdoptedTranscript) {
        self.last_good = None;
        self.adopted = Some(transcript);
    }

    /// The index the next request of a step goes out under.
    pub(crate) fn next_call(&self, turn: NonZeroU64, step: StepId, attempt: NonZeroU32) -> ModelCallIndex {
        ModelCallIndex {
            turn,
            step,
            call: NonZeroU64::new(self.sent.saturating_add(1)).unwrap_or(NonZeroU64::MAX),
            attempt,
        }
    }

    /// Counts a request that went out.
    pub(crate) const fn sent(&mut self) {
        self.sent = self.sent.saturating_add(1);
    }

    /// Remembers the call that answered this step, until the step completes.
    pub(crate) fn remember_answer(&mut self, answered: AnsweredStep) {
        self.answered = Some(answered);
    }

    /// Takes the answered call once the step is complete, so a later retry cannot report the
    /// same step again.
    pub(crate) fn take_answer(&mut self) -> Option<AnsweredStep> {
        self.answered.take()
    }

    /// Remembers what an answered request carried.
    ///
    /// A request carrying the turn's own messages leaves nothing to restore, because the turn
    /// lays those out again on its own.
    pub(crate) fn accepted(&mut self, carried: Option<GatewayRequestMessages>, suffix: &[Message]) {
        self.last_good = carried.map(|messages| AcceptedReplacement {
            current_user_message_index: messages.current_user_message_index(),
            messages: messages.into_messages(),
            suffix: suffix.to_vec(),
        });
    }

    /// The last messages the provider accepted, with what the turn has added since.
    ///
    /// Answers with nothing when the last accepted request carried the turn's own messages, or
    /// when the turn's additions no longer extend what they were then.
    fn restored(&self, suffix: &[Message]) -> Option<GatewayRequestMessages> {
        let good = self.last_good.as_ref()?;
        let added = suffix.strip_prefix(good.suffix.as_slice())?;
        let mut messages = good.messages.clone();
        messages.extend(project_context_notes(added, 0).0);
        Some(GatewayRequestMessages::adopted(
            messages,
            good.current_user_message_index,
        ))
    }
}

/// A [`ModelCallHook`] and the ledger it is run against, for one step's attempts.
pub struct ModelCallSeam<'a> {
    /// The hook.
    pub hook: &'a dyn ModelCallHook,
    /// What the turn remembers between calls.
    pub ledger: &'a mut ModelCallLedger,
    /// Where accepted replacements are kept, when the session keeps them.
    pub adoptions: Option<&'a dyn AdoptedTranscripts>,
}

/// One request a hook was asked about, as it went out.
#[derive(Debug)]
pub(crate) struct HookedCall {
    /// Which call it was.
    pub(crate) call: ModelCallIndex,
    /// What it carried, when that was not the turn's own layout.
    pub(crate) carried: Option<GatewayRequestMessages>,
    /// Whether a refusal may still send it back once with the last messages that were accepted.
    pub(crate) may_restore: bool,
    /// Whether the hook replaced what the call would otherwise have carried with different
    /// messages, so an answer makes it a transcript for the session to adopt and a refusal
    /// may restore the last accepted messages.
    pub(crate) fresh: bool,
    /// How many replies the turn's own layout held when the call was laid out.
    pub(crate) replies: u64,
}

impl HookedCall {
    /// The transcript an answer to this call leaves for the session to adopt, when the hook
    /// replaced what it carried.
    pub(crate) fn adoption(&self, sent: &[Message], reply: &ProviderCompletion) -> Option<AdoptedTranscript> {
        if !self.fresh {
            return None;
        }
        let mut messages = sent.to_vec();
        messages.push(adopted_reply(reply));
        Some(AdoptedTranscript {
            messages,
            replies: NonZeroU64::new(self.replies.saturating_add(1))?,
        })
    }
}

/// One correction per step, held unchanged across transport retries.
pub(crate) enum RefusalRecovery {
    Restore(String),
    Replace(Vec<Message>),
}

impl ModelCallSeam<'_> {
    pub(crate) async fn recover(
        &self,
        hooked: &HookedCall,
        error: &ProviderError,
        sent: &[Message],
    ) -> Option<RefusalRecovery> {
        if hooked.may_restore
            && hooked.fresh
            && let Some(note) = self.hook.rejected(hooked.call, error).await
        {
            return Some(match self.hook.restored_messages(sent, &note) {
                Some(messages) if !messages.is_empty() => RefusalRecovery::Replace(messages),
                _ => RefusalRecovery::Restore(note),
            });
        }
        hooked.carried.as_ref()?;
        self.hook
            .repair(error, sent)
            .filter(|messages| !messages.is_empty() && !same_bytes(messages, sent))
            .map(RefusalRecovery::Replace)
    }

    pub(crate) fn with_hook_images(
        &self,
        host: &VerifiedAttachments,
        messages: &[Message],
    ) -> Option<VerifiedAttachments> {
        let mut held = self.hook.verified_images(messages);
        if held.is_empty() {
            return None;
        }
        held.absorb(host.clone());
        Some(held)
    }

    /// Settles what one request goes out with.
    ///
    /// A request starts from the turn's layout, or, when the session adopted a transcript the
    /// layout still holds the reply of, from that transcript and what followed it. A request sent
    /// again after a refusal the hook answered carries the last messages the provider accepted,
    /// and is not offered to the hook again, so the hook cannot replace the call it was just told
    /// was refused.
    pub(crate) async fn lay_out(
        &mut self,
        call: ModelCallIndex,
        assembled: GatewayRequestMessages,
        recovery: Option<&RefusalRecovery>,
        suffix: &[Message],
    ) -> Option<(GatewayRequestMessages, HookedCall)> {
        let replies = assembled
            .messages()
            .iter()
            .filter(|message| matches!(message, Message::Assistant { .. }))
            .count();
        let replies = u64::try_from(replies).unwrap_or(u64::MAX);
        let replayed = self.adoptions.and_then(|_| self.ledger.replay(&assembled));
        if matches!(recovery, Some(RefusalRecovery::Restore(_))) {
            let restored = self.ledger.restored(suffix).or(replayed);
            let messages = restored.clone().unwrap_or(assembled);
            return Some((
                messages,
                HookedCall {
                    call,
                    carried: restored,
                    may_restore: false,
                    fresh: false,
                    replies,
                },
            ));
        }
        let base = replayed.clone().unwrap_or(assembled);
        let choice = match recovery {
            Some(RefusalRecovery::Replace(messages)) => CallMessages::Replace(messages.clone()),
            _ if self.hook.typed_statuses() => self.hook.before_call(call, &base.with_typed_statuses()).await,
            _ => self.hook.before_call(call, base.messages()).await,
        };
        match choice {
            CallMessages::Abort => None,
            CallMessages::Replace(messages) if !messages.is_empty() => {
                let current = base
                    .messages()
                    .get(base.current_user_message_index())
                    .and_then(|prompt| messages.iter().rposition(|message| message == prompt))
                    .unwrap_or(usize::MAX);
                let mut replaced = GatewayRequestMessages::adopted(messages, current);
                if self.hook.typed_statuses() {
                    replaced = replaced.project_hook_statuses();
                }
                let fresh = !same_bytes(replaced.messages(), base.messages());
                Some((
                    replaced.clone(),
                    HookedCall {
                        call,
                        carried: Some(replaced),
                        may_restore: recovery.is_none(),
                        fresh,
                        replies,
                    },
                ))
            }
            CallMessages::Keep | CallMessages::Replace(_) => Some((
                base,
                HookedCall {
                    call,
                    carried: replayed,
                    may_restore: false,
                    fresh: false,
                    replies,
                },
            )),
        }
    }
}

/// Whether two lists of messages say the same thing, as a request would serialize them.
///
/// Runtime detail a request never carries does not count, so a hook that hands back what it was
/// given has replaced nothing.
fn same_bytes(left: &[Message], right: &[Message]) -> bool {
    match (serde_json::to_vec(left), serde_json::to_vec(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// The note a refusal the hook answered leaves for the model.
pub(crate) const fn refusal_note(text: String) -> Message {
    Message::ContextNote {
        note: trogonai_harness_types::context_note::ContextNote {
            kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeGuidance,
            sources: Vec::new(),
            text,
        },
    }
}
