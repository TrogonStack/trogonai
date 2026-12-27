use std::collections::HashSet;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogonai_harness_host::journal::JournalSequence;
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{PersistedToolResult, PersistedToolStatus, ToolCall, ToolCallId};

use crate::external_work::{
    DispatchState, ExternalDelivery, ExternalDispatchTransition, ExternalOperation, ExternalReceipt,
    ExternalRegistration, MAX_EXTERNAL_OPERATIONS, MAX_EXTERNAL_RESULT_BYTES, MAX_EXTERNAL_RETAINED_BYTES,
    PendingExternalResult,
};

use super::{InputKind, JournalError, JournalEvent, JournalInput, JournalToolResult, JournalTurnId, MAX_INPUTS};

/// Accounting for an accepted input after replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDisposition {
    /// Still waiting to be incorporated into progress.
    Pending,
    /// Incorporated into a durable progress checkpoint.
    Placed,
    /// Withdrawn before incorporation.
    Withdrawn,
    /// Guidance left pending when its owning turn ended.
    TurnEnded,
}

/// The durable input and its placement or withdrawal status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedInput {
    /// The original accepted input.
    pub input: JournalInput,
    /// The numeric turn that accepted it.
    pub turn: NonZeroU64,
    /// How replay accounts for it.
    pub disposition: InputDisposition,
}

/// An interrupted or yielded turn; its intent is evidence, never authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTurn {
    pub(super) progress: super::JournalProgress,
    pub(super) intents: Vec<ToolCall>,
    pub(super) results: Vec<JournalToolResult>,
    pub(super) images: Vec<JournalToolResult>,
    /// Code-mode runs under calls that have no result yet.
    pub(super) scripts: Vec<super::ScriptRecord>,
    /// When the code-mode runs started whose calls the checkpoint answers as
    /// interrupted, and what they changed, for a new call that repeats one of
    /// them.
    pub(super) interrupted_scripts: Vec<super::ScriptRecord>,
    pub(super) yielded: bool,
}

impl OpenTurn {
    /// What a code-mode program under `call` recorded, while the call has no
    /// result.
    #[must_use]
    pub fn script(&self, call: &ToolCallId) -> Option<&super::ScriptRecord> {
        self.scripts.iter().find(|record| record.start.call == *call)
    }

    /// When a code-mode program under `call` started, while the checkpoint
    /// answers the call as interrupted.
    #[must_use]
    pub fn interrupted_script(&self, call: &ToolCallId) -> Option<&super::ScriptStart> {
        self.interrupted(call).map(|record| &record.start)
    }

    /// The changes a code-mode program under `call` started, while the
    /// checkpoint answers the call as interrupted.
    #[must_use]
    pub fn interrupted_script_changes(&self, call: &ToolCallId) -> &[super::RecordedChange] {
        self.interrupted(call).map_or(&[], |record| record.changes.as_slice())
    }

    fn interrupted(&self, call: &ToolCallId) -> Option<&super::ScriptRecord> {
        self.interrupted_scripts
            .iter()
            .find(|record| record.start.call == *call)
    }

    /// What is recorded here about the changes a program started, which readers
    /// from before such records cannot load.
    pub(super) fn script_changes(&self) -> Option<super::codec::ScriptChangeForm> {
        let records = || self.scripts.iter().chain(&self.interrupted_scripts);
        if records().any(super::ScriptRecord::has_commands) {
            Some(super::codec::ScriptChangeForm::Commands)
        } else if records().any(|record| !record.changes.is_empty()) {
            Some(super::codec::ScriptChangeForm::Files)
        } else {
            None
        }
    }

    /// Every known run whose call `checkpoint` answers as interrupted.
    fn scripts_interrupted_in(&self, checkpoint: &RecoveryCheckpoint) -> Vec<super::ScriptRecord> {
        self.interrupted_scripts
            .iter()
            .chain(&self.scripts)
            .filter(|record| interrupted(checkpoint, &record.start.call))
            .map(super::ScriptRecord::interrupted)
            .collect()
    }

    /// The original captured checkpoint.
    #[must_use]
    pub const fn checkpoint(&self) -> &RecoveryCheckpoint {
        &self.progress.checkpoint
    }

    /// Stable host turn identity, when supplied.
    #[must_use]
    pub fn turn_id(&self) -> Option<&JournalTurnId> {
        self.progress.turn_id.as_ref()
    }

    /// Whether the turn yielded explicitly rather than crashing.
    #[must_use]
    pub const fn is_yielded(&self) -> bool {
        self.yielded
    }

    /// Calls with durable intent and no bound or recorded result.
    pub fn ambiguous_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.intents.iter().filter(|call| self.recorded(&call.id).is_none())
    }

    fn recorded(&self, id: &ToolCallId) -> Option<&JournalToolResult> {
        self.results.iter().find(|result| result.call == *id)
    }

    /// Copies progress with unresolved calls answered once: a call that recorded
    /// its result gets it, any other is answered as possibly executed.
    /// This never reruns a call, mutates the journal, or grants resume authority.
    #[must_use]
    pub fn resume_checkpoint(&self) -> RecoveryCheckpoint {
        let mut checkpoint = self.progress.checkpoint.clone();
        for call in &self.intents {
            let result = self.recorded(&call.id).map_or_else(
                || {
                    PersistedToolResult::new(
                        call.id.clone(),
                        call.name.clone(),
                        PersistedToolStatus::Failure,
                        trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
                    )
                },
                JournalToolResult::persisted,
            );
            if let Some(step) = checkpoint
                .execution
                .tool_steps
                .iter_mut()
                .find(|step| step.tool_calls.iter().any(|stored| stored.id == call.id))
            {
                if !step.tool_results.iter().any(|answer| answer.call == call.id) {
                    step.tool_results.push(result);
                }
            } else {
                checkpoint
                    .execution
                    .tool_steps
                    .push(ToolExecutionStep::new(vec![call.clone()], vec![result]));
            }
        }
        super::images::overlay(&mut checkpoint.execution, &self.images);
        checkpoint
    }
}

/// The folded, acknowledged session state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalState {
    pub(super) sequence: JournalSequence,
    pub(super) turn: NonZeroU64,
    pub(super) history: Vec<HistoryTurn>,
    pub(super) history_images: Vec<super::images::HistoryImages>,
    pub(super) context_start: usize,
    pub(super) projections: Vec<super::history::HistoryProjection>,
    pub(super) reply_usage: trogonai_harness_session::reply_usage::ReplyUsageState,
    pub(super) open: Option<OpenTurn>,
    pub(super) inputs: Vec<AcceptedInput>,
    pub(super) last_turn_id: Option<JournalTurnId>,
    pub(super) external: Vec<ExternalOperation>,
    pub(super) subscriptions: crate::external_subscription::SubscriptionBook,
    /// How many times history was rewritten rather than appended to.
    pub(super) history_rewrites: HistoryRewrites,
}

/// Counts history rewrites in this process, so a cache of a history prefix can
/// tell it no longer describes the history. It is bumped where history is
/// assigned, so every rewrite path counts. It is bookkeeping, not session state:
/// two states with equal content are equal whatever their counts, which is what
/// lets a reopened state compare equal to the live one.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct HistoryRewrites(u64);

impl HistoryRewrites {
    pub(super) fn count(self) -> u64 {
        self.0
    }

    pub(super) fn bump(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
}

impl PartialEq for HistoryRewrites {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for HistoryRewrites {}

impl Default for JournalState {
    fn default() -> Self {
        Self {
            sequence: JournalSequence::default(),
            turn: NonZeroU64::MIN,
            history: Vec::new(),
            history_images: Vec::new(),
            context_start: 0,
            projections: Vec::new(),
            reply_usage: Default::default(),
            open: None,
            inputs: Vec::new(),
            last_turn_id: None,
            external: Vec::new(),
            subscriptions: Default::default(),
            history_rewrites: HistoryRewrites::default(),
        }
    }
}

impl JournalState {
    /// Canonical host-owned subscription evidence, independent of model execution.
    #[must_use]
    pub fn subscriptions(&self) -> &crate::external_subscription::SubscriptionBook {
        &self.subscriptions
    }

    /// Validates the exact next lifecycle action before a host attempts persistence.
    pub fn subscription_transition(
        &self,
        change: &crate::external_subscription::SubscriptionChange,
    ) -> Result<crate::external_subscription::SubscriptionBook, crate::external_subscription::SubscriptionError> {
        let safe = self
            .open
            .as_ref()
            .is_some_and(|open| open.ambiguous_calls().next().is_none());
        self.subscriptions.transition(
            change,
            &self.external,
            self.sequence.successor().map_err(JournalError::from)?,
            safe,
        )
    }

    /// Every completed reply acknowledged by this journal, including before a turn committed.
    #[must_use]
    pub fn reply_usage(&self) -> &trogonai_harness_session::reply_usage::ReplyUsageState {
        &self.reply_usage
    }

    pub(super) fn image_results_mut(&mut self) -> impl Iterator<Item = &mut JournalToolResult> {
        self.open
            .iter_mut()
            .flat_map(|open| open.results.iter_mut().chain(&mut open.images))
            .chain(self.history_images.iter_mut().flat_map(|turn| &mut turn.results))
    }

    /// Numeric identity of the next or currently open turn.
    #[must_use]
    pub const fn turn_id(&self) -> NonZeroU64 {
        self.turn
    }

    /// Everything but history: what undoing a change needs, since a change that
    /// does not rewrite history only appends to it. The literal names every
    /// field so a new one cannot be left out.
    pub(super) fn clone_without_history(&self) -> Self {
        Self {
            sequence: self.sequence,
            turn: self.turn,
            history: Vec::new(),
            history_images: self.history_images.clone(),
            context_start: self.context_start,
            projections: self.projections.clone(),
            reply_usage: self.reply_usage.clone(),
            open: self.open.clone(),
            inputs: self.inputs.clone(),
            last_turn_id: self.last_turn_id.clone(),
            external: self.external.clone(),
            subscriptions: self.subscriptions.clone(),
            history_rewrites: self.history_rewrites,
        }
    }

    /// Committed history, including compaction and interrupted turns.
    #[must_use]
    pub fn history(&self) -> &[HistoryTurn] {
        &self.history
    }

    /// A turn preserved for explicit resume or handoff.
    #[must_use]
    pub const fn open_turn(&self) -> Option<&OpenTurn> {
        self.open.as_ref()
    }

    /// All accepted identities and their durable accounting.
    #[must_use]
    pub fn inputs(&self) -> &[AcceptedInput] {
        &self.inputs
    }

    /// Inputs replayed in acceptance order without dropping follow-ups.
    pub fn pending_inputs(&self) -> impl Iterator<Item = &AcceptedInput> {
        self.inputs
            .iter()
            .filter(|input| input.disposition == InputDisposition::Pending)
    }

    /// Retained host registrations and result receipts, including closed tombstones.
    #[must_use]
    pub fn external_operations(&self) -> &[ExternalOperation] {
        &self.external
    }

    /// Exact applied results for this yielded turn, with no unresolved call intent.
    /// Execution still requires a separately checked current host claim.
    #[must_use]
    pub fn has_confirmed_yielded_results(&self) -> bool {
        let Some(open) = self
            .open
            .as_ref()
            .filter(|open| open.is_yielded() && open.ambiguous_calls().next().is_none())
        else {
            return false;
        };
        self.external.iter().any(|operation| {
            operation.turn == self.turn
                && operation.applied
                && operation.result.as_ref().is_some_and(|retained| {
                    open.intents.contains(&operation.registration.call)
                        && open.recorded(&operation.registration.call.id) == Some(&retained.result)
                })
        })
    }

    /// Accepted external completions awaiting explicit application by a worker.
    pub fn pending_external_results(&self) -> impl Iterator<Item = &PendingExternalResult> {
        self.external.iter().filter_map(ExternalOperation::pending_result)
    }

    pub(super) fn external_intake_extension_events(&self, next: &Self) -> Option<u64> {
        if next.external.len() < self.external.len() {
            return None;
        }
        let mut added = 0_u64;
        for (old, new) in self.external.iter().zip(&next.external) {
            if old.producer != new.producer
                || old.registration != new.registration
                || old.turn != new.turn
                || old.closed != new.closed
                || old.applied != new.applied
                || old.dispatch != new.dispatch
            {
                return None;
            }
            match (&old.result, &new.result) {
                (None, Some(_)) if !old.closed => added += 1,
                (a, b) if a == b => {}
                _ => return None,
            }
        }
        for new in &next.external[self.external.len()..] {
            if new.closed || new.applied || new.turn != self.turn || new.dispatch != DispatchState::Prepared {
                return None;
            }
            added += 1 + u64::from(new.result.is_some());
        }
        Some(added + self.subscriptions.intake_extension_events(&next.subscriptions)?)
    }

    pub(super) fn apply(&mut self, event: &JournalEvent) -> Result<(), JournalError> {
        self.apply_replacing(event).map(|_| ())
    }

    /// Applies `event`, handing back the history it replaced when it rewrote
    /// history rather than appending to it. Only here is it known which events
    /// rewrite, so an undo of the change takes the old history from here.
    pub(super) fn apply_replacing(&mut self, event: &JournalEvent) -> Result<Option<Vec<HistoryTurn>>, JournalError> {
        let mut replaced = None;
        match event {
            JournalEvent::SubscriptionChanged(change) => {
                let next = self.subscription_transition(change).map_err(|error| match error {
                    crate::external_subscription::SubscriptionError::Capacity => JournalError::TooLarge,
                    _ => JournalError::Invalid,
                })?;
                if let crate::external_subscription::SubscriptionAction::Apply { receipts } = &change.action {
                    let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
                    open.progress.checkpoint = open.resume_checkpoint();
                    open.intents.clear();
                    open.results.clear();
                    let execution = &mut open.progress.checkpoint.execution;
                    for receipt in receipts {
                        if receipt.event.kind != crate::external_subscription::SubscriptionEventKind::Progress {
                            execution.external_observations.push(
                                trogonai_harness_types::external_observation::PersistedExternalObservation {
                                    after_tool_steps: execution.tool_steps.len(),
                                    observation: trogonai_harness_types::external_observation::ExternalObservation {
                                        producer: receipt.producer.as_str().to_owned(),
                                        subscription: receipt.event.subscription.as_str().to_owned(),
                                        generation: receipt.event.generation.get(),
                                        delivery: receipt.event.delivery.as_str().to_owned(),
                                        position: receipt.event.position.get(),
                                        text: receipt.event.text.clone(),
                                    },
                                },
                            );
                        }
                    }
                }
                self.subscriptions = next;
            }
            JournalEvent::ExternalDispatchChanged(transition) => {
                self.transition_external_dispatch(transition)?;
            }
            JournalEvent::ExternalOperationRegistered(registration) => {
                self.register_external(registration)?;
            }
            JournalEvent::ExternalResultAccepted(delivery) => {
                self.accept_external(delivery)?;
            }
            JournalEvent::ExternalResultApplied(receipt) => {
                self.apply_external(receipt)?;
            }
            JournalEvent::ReplyUsage(reply) => {
                self.reply_usage
                    .record(reply.clone())
                    .map_err(|_| JournalError::Invalid)?;
            }
            JournalEvent::TurnProgress(progress) => {
                if progress.checkpoint.turn_id != self.turn {
                    return Err(JournalError::Order);
                }
                validate_checkpoint(&progress.checkpoint)?;
                let mut progress = *progress.clone();
                let mut intents = Vec::new();
                let mut results = Vec::new();
                let mut scripts = Vec::new();
                let mut interrupted_scripts = Vec::new();
                if let Some(open) = &self.open {
                    if progress.checkpoint.authority != open.progress.checkpoint.authority
                        || progress.checkpoint.user != open.progress.checkpoint.user
                    {
                        return Err(JournalError::Invalid);
                    }
                    match (&progress.turn_id, &open.progress.turn_id) {
                        (Some(new), Some(old)) if new != old => return Err(JournalError::Invalid),
                        (Some(_), None) => return Err(JournalError::Invalid),
                        (None, old) => progress.turn_id = old.clone(),
                        _ => {}
                    }
                    for call in &open.intents {
                        let stored = progress
                            .checkpoint
                            .execution
                            .tool_steps
                            .iter()
                            .find_map(|step| step.tool_calls.iter().find(|stored| stored.id == call.id));
                        if stored.is_some_and(|stored| stored != call) {
                            return Err(JournalError::Invalid);
                        }
                        if !answered(&progress.checkpoint, &call.id) {
                            intents.push(call.clone());
                            results.extend(open.recorded(&call.id).cloned());
                            scripts.extend(open.script(&call.id).cloned());
                        }
                    }
                    interrupted_scripts = open.scripts_interrupted_in(&progress.checkpoint);
                }
                for operation in &mut self.external {
                    if operation.turn == self.turn
                        && operation.never_sent()
                        && answered(&progress.checkpoint, &operation.registration.call.id)
                    {
                        operation.closed = true;
                    }
                }
                let mut placed = HashSet::new();
                for id in &progress.placed {
                    if !placed.insert(id) {
                        return Err(JournalError::Invalid);
                    }
                    let input = self
                        .inputs
                        .iter_mut()
                        .find(|input| input.input.id == *id)
                        .ok_or(JournalError::Invalid)?;
                    if input.disposition != InputDisposition::Pending {
                        return Err(JournalError::Invalid);
                    }
                    input.disposition = InputDisposition::Placed;
                }
                self.open = Some(OpenTurn {
                    progress,
                    intents,
                    results,
                    images: Vec::new(),
                    scripts,
                    interrupted_scripts,
                    yielded: false,
                });
            }
            JournalEvent::ToolRerun(id) => {
                let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
                if !open.intents.iter().any(|call| call.id == *id) || open.recorded(id).is_some() {
                    return Err(JournalError::Invalid);
                }
                for step in &mut open.progress.checkpoint.execution.tool_steps {
                    step.tool_calls.retain(|call| call.id != *id);
                    step.tool_results.retain(|result| result.call != *id);
                }
                open.progress
                    .checkpoint
                    .execution
                    .tool_steps
                    .retain(|step| !step.tool_calls.is_empty());
                open.yielded = false;
            }
            JournalEvent::ToolIntent(calls) => {
                let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
                if calls.is_empty() || calls.len().saturating_add(open.intents.len()) > 128 || open.yielded {
                    return Err(JournalError::Invalid);
                }
                let mut ids: HashSet<_> = open.intents.iter().map(|call| &call.id).collect();
                for call in calls {
                    if !ids.insert(&call.id) || answered(&open.progress.checkpoint, &call.id) {
                        return Err(JournalError::Invalid);
                    }
                    if let Some(stored) = open
                        .progress
                        .checkpoint
                        .execution
                        .tool_steps
                        .iter()
                        .flat_map(|step| &step.tool_calls)
                        .find(|stored| stored.id == call.id)
                        && stored != call
                    {
                        return Err(JournalError::Invalid);
                    }
                }
                open.intents.extend(calls.clone());
            }
            JournalEvent::ToolResult(result) => {
                let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
                let Some(call) = open.intents.iter().find(|call| call.id == result.call) else {
                    return Ok(None);
                };
                if call.name != result.tool_name {
                    return Err(JournalError::Invalid);
                }
                open.results.retain(|stored| stored.call != result.call);
                open.results.push(result.clone());
                // A call with its result is never rerun, so its program's
                // record has nothing left to answer.
                open.scripts.retain(|record| record.start.call != result.call);
                for operation in &mut self.external {
                    if operation.turn == self.turn && operation.registration.call.id == result.call {
                        operation.closed = true;
                    }
                }
            }
            JournalEvent::ScriptStarted(start) => {
                let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
                if !open.ambiguous_calls().any(|call| call.id == start.call) || open.script(&start.call).is_some() {
                    return Err(JournalError::Invalid);
                }
                open.scripts.push(super::ScriptRecord::started(start.clone()));
            }
            JournalEvent::ScriptAnswered(answer) => {
                self.script_mut(&answer.call)?
                    .answered(answer)
                    .map_err(|()| JournalError::Invalid)?;
            }
            JournalEvent::ScriptChangeStarted(start) => {
                self.script_mut(&start.call)?
                    .change_started(start)
                    .map_err(|()| JournalError::Invalid)?;
            }
            JournalEvent::ScriptChangeEnded(end) => {
                self.script_mut(&end.call)?
                    .change_ended(end)
                    .map_err(|()| JournalError::Invalid)?;
            }
            JournalEvent::ScriptDiverged(divergence) => {
                self.script_mut(&divergence.call)?
                    .diverged(divergence)
                    .map_err(|()| JournalError::Invalid)?;
            }
            JournalEvent::TurnCommitted(turn) => {
                if self.history.len() >= crate::kernel_checkpoint::MAX_HISTORY_TURNS {
                    return Err(JournalError::TooLarge);
                }
                if let Some(open) = &self.open
                    && turn.user() != Some(&open.progress.checkpoint.user)
                {
                    return Err(JournalError::Invalid);
                }
                self.history.push(turn.clone());
                self.end_turn()?;
            }
            JournalEvent::TurnProgressCleared => {
                if self.open.is_none() {
                    return Err(JournalError::Invalid);
                }
                self.clear_progress();
            }
            JournalEvent::ContextCompacted(replacement) => {
                replaced = Some(self.replace_history(replacement)?);
            }
            JournalEvent::HistoryReplaced(history) => {
                if history.len() > crate::kernel_checkpoint::MAX_HISTORY_TURNS || self.open.is_some() {
                    return Err(JournalError::Invalid);
                }
                replaced = Some(std::mem::replace(&mut self.history, history.clone()));
                self.history_rewrites.bump();
                self.history_images.clear();
                self.context_start = 0;
                self.projections.clear();
            }
            JournalEvent::InputAccepted(input) => {
                if self.inputs.len() >= MAX_INPUTS || input.text.len() > 64 * 1024 {
                    return Err(JournalError::TooLarge);
                }
                if input.text.is_empty()
                    || self.inputs.iter().any(|stored| stored.input.id == input.id)
                    || (input.kind == InputKind::Steer && self.open.is_none())
                {
                    return Err(JournalError::Invalid);
                }
                self.inputs.push(AcceptedInput {
                    input: input.clone(),
                    turn: self.turn,
                    disposition: InputDisposition::Pending,
                });
            }
            JournalEvent::InputWithdrawn(id) => {
                let input = self
                    .inputs
                    .iter_mut()
                    .find(|input| input.input.id == *id)
                    .ok_or(JournalError::Invalid)?;
                if input.disposition != InputDisposition::Pending {
                    return Err(JournalError::Invalid);
                }
                input.disposition = InputDisposition::Withdrawn;
            }
            JournalEvent::TurnYielded => {
                let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
                if open.yielded {
                    return Err(JournalError::Invalid);
                }
                open.yielded = true;
            }
        }
        Ok(replaced)
    }

    /// The record of the program running under `call`, which has no result yet.
    fn script_mut(&mut self, call: &ToolCallId) -> Result<&mut super::ScriptRecord, JournalError> {
        self.open
            .as_mut()
            .and_then(|open| open.scripts.iter_mut().find(|record| record.start.call == *call))
            .ok_or(JournalError::Invalid)
    }

    pub(super) fn end_turn(&mut self) -> Result<(), JournalError> {
        self.turn = self
            .turn
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(JournalError::Order)?;
        self.clear_progress();
        Ok(())
    }

    fn clear_progress(&mut self) {
        for operation in &mut self.external {
            operation.closed = true;
        }
        if let Some(open) = self.open.take() {
            self.last_turn_id = open.progress.turn_id;
        }
        for input in &mut self.inputs {
            if input.input.kind == InputKind::Steer && input.disposition == InputDisposition::Pending {
                input.disposition = InputDisposition::TurnEnded;
            }
        }
    }

    fn register_external(&mut self, registration: &ExternalRegistration) -> Result<(), JournalError> {
        if self.external.len() >= MAX_EXTERNAL_OPERATIONS {
            return Err(JournalError::TooLarge);
        }
        let open = self.open.as_ref().ok_or(JournalError::Invalid)?;
        let call = &registration.operation.call;
        if open.yielded
            || open.recorded(&call.id).is_some()
            || !open.intents.iter().any(|intent| intent == call)
            || self.external.iter().any(|existing| {
                existing.registration.id == registration.operation.id
                    || (existing.turn == self.turn && existing.registration.call.id == call.id)
            })
        {
            return Err(JournalError::Invalid);
        }
        self.external.push(ExternalOperation {
            producer: registration.producer.clone(),
            registration: registration.operation.clone(),
            turn: self.turn,
            closed: false,
            result: None,
            applied: false,
            dispatch: DispatchState::Prepared,
        });
        self.validate_external()
    }

    fn accept_external(&mut self, delivery: &ExternalDelivery) -> Result<(), JournalError> {
        let sequence = self.sequence.successor()?;
        let operation = self
            .external
            .iter_mut()
            .find(|operation| {
                operation.producer == delivery.producer && operation.registration.id == delivery.operation
            })
            .ok_or(JournalError::Invalid)?;
        if operation.closed || operation.result.is_some() || operation.turn != self.turn {
            return Err(JournalError::Invalid);
        }
        operation.result = Some(PendingExternalResult {
            receipt: ExternalReceipt {
                producer: delivery.producer.clone(),
                operation: delivery.operation.clone(),
                delivery: delivery.delivery.clone(),
                sequence,
            },
            result: delivery.result.clone(),
        });
        self.validate_external()
    }

    fn apply_external(&mut self, receipt: &ExternalReceipt) -> Result<(), JournalError> {
        let index = self
            .external
            .iter()
            .position(|operation| {
                operation.producer == receipt.producer && operation.registration.id == receipt.operation
            })
            .ok_or(JournalError::Invalid)?;
        let operation = &self.external[index];
        let pending = operation.result.as_ref().ok_or(JournalError::Invalid)?;
        if pending.receipt != *receipt || operation.closed || operation.applied || operation.turn != self.turn {
            return Err(JournalError::Invalid);
        }
        let open = self.open.as_mut().ok_or(JournalError::Invalid)?;
        if !open.intents.contains(&operation.registration.call) || open.recorded(&pending.result.call).is_some() {
            return Err(JournalError::Invalid);
        }
        open.results.push(pending.result.clone());
        self.external[index].applied = true;
        self.external[index].closed = true;
        Ok(())
    }

    fn transition_external_dispatch(&mut self, transition: &ExternalDispatchTransition) -> Result<(), JournalError> {
        let operation = self
            .external
            .iter_mut()
            .find(|operation| {
                operation.producer == transition.producer && operation.registration.id == transition.operation
            })
            .ok_or(JournalError::Invalid)?;
        if operation.closed || operation.result.is_some() || operation.turn != self.turn {
            return Err(JournalError::Invalid);
        }
        let permitted = matches!(
            (&operation.dispatch, &transition.state),
            (
                DispatchState::Prepared | DispatchState::ReconciledAbsent,
                DispatchState::Attempted
            ) | (DispatchState::Attempted, DispatchState::Indeterminate)
                | (
                    DispatchState::Attempted | DispatchState::Indeterminate,
                    DispatchState::Accepted(_) | DispatchState::ReconciledAbsent
                )
        );
        if !permitted {
            return Err(JournalError::Invalid);
        }
        operation.dispatch = transition.state.clone();
        self.validate_external()
    }

    pub(super) fn validate_external(&self) -> Result<(), JournalError> {
        if self.external.len() > MAX_EXTERNAL_OPERATIONS {
            return Err(JournalError::TooLarge);
        }
        let mut operations = HashSet::new();
        let mut calls = HashSet::new();
        let mut receipt_sequences = HashSet::new();
        let mut retained_bytes = 0_usize;
        for operation in &self.external {
            if !operations.insert(&operation.registration.id)
                || !calls.insert((operation.turn, &operation.registration.call.id))
                || operation.turn > self.turn
                || (operation.applied && (!operation.closed || operation.result.is_none()))
            {
                return Err(JournalError::Invalid);
            }
            match &operation.dispatch {
                DispatchState::Accepted(acceptance)
                    if acceptance.producer != operation.producer
                        || acceptance.operation != operation.registration.id
                        || acceptance.request_digest != operation.registration.request_digest =>
                {
                    return Err(JournalError::Invalid);
                }
                DispatchState::Completed => return Err(JournalError::Invalid),
                _ => {}
            }
            if !operation.closed {
                let open = self.open.as_ref().ok_or(JournalError::Invalid)?;
                if operation.turn != self.turn
                    || !open.intents.contains(&operation.registration.call)
                    || open.recorded(&operation.registration.call.id).is_some()
                {
                    return Err(JournalError::Invalid);
                }
            }
            if let Some(accepted) = &operation.result {
                if accepted.receipt.producer != operation.producer
                    || accepted.receipt.operation != operation.registration.id
                    || accepted.receipt.sequence.get() == 0
                    || accepted.receipt.sequence.get() > self.sequence.get().saturating_add(1)
                    || !receipt_sequences.insert(accepted.receipt.sequence.get())
                    || accepted.result.call != operation.registration.call.id
                    || accepted.result.tool_name != operation.registration.call.name
                    || !accepted.result.images.is_empty()
                    || !accepted.result.stored_images.is_empty()
                {
                    return Err(JournalError::Invalid);
                }
                if accepted.result.output.len() > MAX_EXTERNAL_RESULT_BYTES {
                    return Err(JournalError::TooLarge);
                }
            }
            retained_bytes = retained_bytes
                .checked_add(serde_json::to_vec(operation).map_err(|_| JournalError::Invalid)?.len())
                .ok_or(JournalError::TooLarge)?;
            if retained_bytes > MAX_EXTERNAL_RETAINED_BYTES {
                return Err(JournalError::TooLarge);
            }
        }
        Ok(())
    }
}

fn answer<'a>(checkpoint: &'a RecoveryCheckpoint, id: &ToolCallId) -> Option<&'a PersistedToolResult> {
    checkpoint
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_results)
        .find(|result| result.call == *id)
}

fn answered(checkpoint: &RecoveryCheckpoint, id: &ToolCallId) -> bool {
    answer(checkpoint, id).is_some()
}

/// Whether `checkpoint` says the call was running when its process died.
pub(super) fn interrupted(checkpoint: &RecoveryCheckpoint, id: &ToolCallId) -> bool {
    answer(checkpoint, id).is_some_and(|result| result.output == trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT)
}

pub(super) fn validate_checkpoint(checkpoint: &RecoveryCheckpoint) -> Result<(), JournalError> {
    let mut calls = HashSet::new();
    for step in &checkpoint.execution.tool_steps {
        let mut answers = HashSet::new();
        for call in &step.tool_calls {
            if !calls.insert(&call.id) {
                return Err(JournalError::Invalid);
            }
        }
        for answer in &step.tool_results {
            if !answers.insert(&answer.call)
                || !step
                    .tool_calls
                    .iter()
                    .any(|call| call.id == answer.call && call.name == answer.tool_name)
            {
                return Err(JournalError::Invalid);
            }
        }
    }
    Ok(())
}
