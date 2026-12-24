//! What a surface is told about a tool call while it is still a guess.
//!
//! Two ledgers keep that promise. One remembers which rows were opened, so a
//! turn that ends early can close the ones still open. The other remembers which
//! calls were already settled, so a call that reaches its ending twice is
//! written down once. Both are keyed by call id, and a call that changed id
//! mid-stream is found under either.
//!
//! Not every tool gets a provisional row. A tool that asks a person something,
//! or that changes a file, is announced only once the runtime has decided it may run:
//! showing "Writing config.toml" for a write that permission is about to refuse
//! is a lie the person has to un-read.

use std::borrow::Cow;

use trogonai_harness_contracts::DenialReason;
use trogonai_harness_contracts::failure::FieldCorrection;
use trogonai_harness_contracts::mutation::result_is_noop;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_text::diff::{DiffEntryPayload, PreviewSummary};
use trogonai_harness_text::secrets::mask_secrets;
use trogonai_harness_text::{MAX_ENCODED_LABEL_BYTES, ProseDisplay, TerminalSafe};
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_tooling::managed_execution::model_output_delta;
use trogonai_harness_tooling::subagent_label::{subagent_failure_label, subagent_status_line};
use trogonai_harness_tooling::{Registry, is_provider_search_alias};
use trogonai_harness_types::chat::ArgumentIntegrity;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::result::{
    CommandProcessOutcome, TerminalActionPresentation, TerminalFailurePresentation, TerminalReturnPresentation,
    ToolDeferral,
};
use trogonai_harness_types::web::{WebFetchArtifactState, WebFetchCompletion, WebSearchCompletion};
use trogonai_harness_types::{
    FinishedTool, ProvisionalTool, StartedTool, StepId, ToolActivityKind, ToolCall, ToolCallId, ToolLifecycleEvent,
    ToolLifecycleId, ToolName, ToolOutcome, ToolOutcomeKind, ToolPresentationGroupId, TurnId,
};

use crate::runtime_deps::DiffMarkerStyles;
use crate::tool_admission::permission_denied_status_label;
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};

use crate::constants::{
    FAILURE_PREFIX, MAX_FAILURE_DETAIL_BYTES, PREFLIGHT_FAILED, SHELL_CALL_ALIAS, SHELL_TOOL_NAME, TOOL_TRACE_SCOPE,
    UI_ACTIVITY_TRACE_SCOPE,
};

/// A lifecycle event could not be delivered.
///
/// Nothing reads a reason, so there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tool lifecycle event could not be delivered")]
pub struct LifecycleDeliveryFailedError;

/// Where what happened to a tool call is published.
pub trait ToolLifecycleSink {
    /// Publishes one event.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the surface could not take it.
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError>;
}

/// Whether a stream that opened this name may already have run at the provider.
///
/// A provider-executed tool has finished by the time the runtime hears about it, so a row
/// opened for one is never settled by an interruption: the call did happen.
#[must_use]
pub fn stream_start_may_have_executed_at_provider(registry: &Registry, tool_name: &str) -> bool {
    if is_provider_search_alias(tool_name) {
        return true;
    }
    let Ok(name) = ToolName::new(tool_name) else {
        return false;
    };
    registry.get(&name).is_some_and(|tool| tool.is_provider_executed())
}

/// What kind of work a tool of this name does, as a surface draws it.
///
/// A provider's own search alias is not in the registry and is still a read.
#[must_use]
pub fn activity_kind(registry: &Registry, tool_name: &ToolName) -> ToolActivityKind {
    if is_provider_search_alias(tool_name.as_str()) {
        return ToolActivityKind::Read;
    }
    registry.activity_kind(tool_name)
}

/// What kind of work one call is, with its own arguments taken into account.
#[must_use]
pub fn activity_kind_for_call(registry: &Registry, call: &ToolCall) -> ToolActivityKind {
    if is_provider_search_alias(call.name.as_str()) {
        return ToolActivityKind::Read;
    }
    registry.activity_kind_for_call(call)
}

/// What the model said of its own in a step that also asked for tools.
///
/// The step's own words and its tool calls are drawn one after the other, so
/// the words have to be closed off before the tools start. A question the
/// person is about to be asked closes them itself, and a step that said
/// nothing has nothing to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepSpeech {
    /// The model said nothing of its own.
    Silent,
    /// The model spoke, and its words are closed off before the tools show.
    SpokeAndBreaks,
    /// The model spoke into a question, which closes the words itself.
    SpokeIntoAQuestion,
}

impl StepSpeech {
    /// What a step said, given the text it shows and what its first call is.
    ///
    /// The text is what the step actually puts in front of the person, which is
    /// nothing at all when the provider already ran everything it asked for:
    /// there is no step to draw, so there is nothing to close off either.
    #[must_use]
    pub fn of(shown: Option<&str>, first_call_asks: bool) -> Self {
        match shown {
            Some(text) if !text.is_empty() => {
                if first_call_asks {
                    Self::SpokeIntoAQuestion
                } else {
                    Self::SpokeAndBreaks
                }
            }
            _ => Self::Silent,
        }
    }

    /// Whether the model said anything of its own in this step.
    #[must_use]
    pub const fn spoke(self) -> bool {
        !matches!(self, Self::Silent)
    }

    /// Whether the step writes a line break before its tools are drawn.
    #[must_use]
    pub const fn breaks_the_line(self) -> bool {
        matches!(self, Self::SpokeAndBreaks)
    }
}

/// What a step saw, for deciding which block its tool calls are drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ToolPresentationGroupObservation {
    /// The step asked for at least one tool the person can see.
    pub has_visible_tool_calls: bool,
    /// The step produced assistant text the person can see.
    pub has_visible_text: bool,
    /// A tool row was opened during the step.
    pub saw_tool_start: bool,
    /// Assistant text arrived after that row was opened.
    pub saw_visible_text_after_tool_start: bool,
}

/// Which block a step's tools belong to, and which block stays open after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolPresentationGroupTransition {
    /// The block this step's tool rows are drawn in.
    pub tool_group: Option<ToolPresentationGroupId>,
    /// The block the next step continues into, when it continues into one.
    pub active_group: Option<ToolPresentationGroupId>,
}

/// The block a step's tools are drawn in.
///
/// A block that already belongs to this turn is continued rather than replaced,
/// so consecutive steps of one turn draw their tools together.
#[must_use]
pub fn presentation_group_for_step(
    active_group: Option<ToolPresentationGroupId>,
    turn: TurnId,
    step: StepId,
) -> ToolPresentationGroupId {
    match active_group {
        Some(group) if group.turn == turn => group,
        _ => ToolPresentationGroupId::new(turn, step),
    }
}

/// Where a step leaves the block its tools were drawn in.
///
/// Text closes a block: once the model has said something, the tools it asks for
/// next belong under what it said rather than above it.
#[must_use]
pub fn transition_presentation_group(
    active_group: Option<ToolPresentationGroupId>,
    tool_group: Option<ToolPresentationGroupId>,
    turn: TurnId,
    step: StepId,
    observation: ToolPresentationGroupObservation,
) -> ToolPresentationGroupTransition {
    let mut resolved_tool_group = tool_group;
    if observation.has_visible_tool_calls
        && (resolved_tool_group.is_none() || (!observation.saw_tool_start && observation.has_visible_text))
    {
        resolved_tool_group = Some(ToolPresentationGroupId::new(turn, step));
    }

    let mut next_active_group = active_group;
    if observation.has_visible_tool_calls {
        next_active_group = resolved_tool_group;
    }
    if observation.saw_visible_text_after_tool_start
        || (observation.has_visible_text && !observation.has_visible_tool_calls)
    {
        next_active_group = None;
    }

    ToolPresentationGroupTransition {
        tool_group: resolved_tool_group,
        active_group: next_active_group,
    }
}

/// The progress line a provisional row carries.
fn provisional_progress_label(tool_name: &str, action_label: &str, label_value: Option<&str>) -> String {
    let shell = tool_name == SHELL_CALL_ALIAS || tool_name == SHELL_TOOL_NAME;
    let action = if label_value.is_none() && shell {
        "Preparing command"
    } else {
        action_label
    };

    match label_value {
        Some(value) => {
            let style = trogonai_harness_text::theme::current().tool_stdout_style;
            format!("● {action}\x1b[0m {style}{value}\x1b[0m")
        }
        None => format!("● {action}\x1b[0m"),
    }
}

/// Whether a tool of this name gets a row before the runtime has decided anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartPreflight {
    /// It does not: the person is told about this call once it is admitted.
    Ineligible,
    /// It does, under this label.
    Eligible {
        /// What the row says while the call runs.
        action_label: String,
        /// What kind of work the row draws.
        activity_kind: ToolActivityKind,
    },
}

/// What a row says about a call the model is still naming.
///
/// Nothing chooses between them.
#[derive(Debug, Clone, Copy)]
pub struct ProvisionalRow<'a> {
    /// The call, as the stream has named it so far.
    pub tool_id: &'a str,
    /// The tool.
    pub tool_name: &'a ToolName,
    /// What kind of work the row draws.
    pub activity_kind: ToolActivityKind,
    /// What the row says while the call runs.
    pub action_label: &'a str,
    /// What the arguments call this call, once they have said.
    pub label_value: Option<&'a str>,
}

/// One row opened on a name the model was still streaming.
/// The row one call's ending is published against.
struct TerminalTarget {
    call: ToolCall,
    tracked_id: Option<ToolCallId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedStatus {
    id: ToolCallId,
    tool_name: ToolName,
    label_value: Option<String>,
}

/// The rows opened before the runtime admitted anything, and the calls already settled.
#[derive(Debug, Default)]
pub struct ProvisionalToolStatuses {
    tracked: Vec<TrackedStatus>,
    terminal_ids: Vec<ToolCallId>,
    presentation_group: Option<ToolPresentationGroupId>,
}

impl ProvisionalToolStatuses {
    /// Nothing opened and nothing settled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tracked: Vec::new(),
            terminal_ids: Vec::new(),
            presentation_group: None,
        }
    }

    /// The block the rows opened from here are drawn in.
    #[must_use]
    pub const fn presentation_group(&self) -> Option<ToolPresentationGroupId> {
        self.presentation_group
    }

    /// Draws the rows opened from here in this block.
    pub const fn draw_in(&mut self, group: Option<ToolPresentationGroupId>) {
        self.presentation_group = group;
    }

    /// Whether a tool of this name gets a row before the runtime has admitted the call.
    ///
    /// [`None`] means the registry has never heard of the name, which is not the
    /// same as a name it knows and will not announce early: an unknown name is
    /// still tool payload the turn has to account for.
    #[must_use]
    pub fn preflight(registry: &Registry, tool_name: &str) -> Option<StartPreflight> {
        if is_provider_search_alias(tool_name) {
            return Some(StartPreflight::Eligible {
                action_label: "Searching".to_owned(),
                activity_kind: ToolActivityKind::Read,
            });
        }
        let lookup_name = if tool_name == SHELL_CALL_ALIAS {
            SHELL_TOOL_NAME
        } else {
            tool_name
        };
        let tool = registry.get(&ToolName::new(lookup_name).ok()?)?;
        let presentation = tool.presentation();
        match presentation.activity_kind {
            ToolActivityKind::Ask | ToolActivityKind::Write | ToolActivityKind::Edit => {
                Some(StartPreflight::Ineligible)
            }
            activity_kind => Some(StartPreflight::Eligible {
                action_label: presentation.action_label.into_owned(),
                activity_kind,
            }),
        }
    }

    /// Opens a row for a call the model is still naming.
    ///
    /// A call with no identity gets no row: a row nothing can be matched back to
    /// is a row nothing can close.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the row itself could not be
    /// published, in which case nothing is left tracked. A progress line that
    /// fails to follow leaves the row standing, because the row is what the
    /// person is waiting for and the line only says more about it.
    pub fn publish(
        &mut self,
        sink: &dyn ToolLifecycleSink,
        tracer: &Tracer,
        turn: TurnId,
        row: ProvisionalRow<'_>,
    ) -> Result<(), LifecycleDeliveryFailedError> {
        let ProvisionalRow {
            tool_id,
            tool_name,
            activity_kind,
            action_label,
            label_value,
        } = row;
        let Ok(id) = ToolCallId::new(tool_id) else {
            trace_log!(
                tracer,
                UI_ACTIVITY_TRACE_SCOPE,
                "suppressed provisional lifecycle with missing identity turn_id={}",
                turn.get()
            );
            return Ok(());
        };

        let label = provisional_progress_label(tool_name.as_str(), action_label, label_value);
        let recorded = self.record_tracked(&id, tool_name, label_value);
        let published = sink.push(ToolLifecycleEvent::Provisional(ProvisionalTool {
            id: ToolLifecycleId::new(turn, id.clone()),
            presentation_group: self.presentation_group,
            tool_name: Some(tool_name.clone()),
            activity_kind,
        }));
        if let Err(failure) = published {
            if recorded {
                self.forget(&id);
            }
            return Err(failure);
        }
        let _ = sink.push(ToolLifecycleEvent::Progress {
            id: ToolLifecycleId::new(turn, id),
            text: label,
        });
        Ok(())
    }

    /// Closes the row for a call whose arguments were not one JSON document.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published.
    pub fn finish_malformed_tool_arguments(
        &self,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        call: &ToolCall,
    ) -> Result<(), LifecycleDeliveryFailedError> {
        let Some(call_id) = self.visible_id(call) else {
            return Ok(());
        };
        let reason = match call.argument_integrity() {
            ArgumentIntegrity::NonObjectJson => "non-object arguments",
            ArgumentIntegrity::MalformedJson | ArgumentIntegrity::Valid => "invalid JSON arguments",
        };
        let summary = format!(
            "{} failed: {reason}",
            fallback_tool_display(registry, call.name.as_str())
        );
        sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
            id: ToolLifecycleId::new(turn, call_id.clone()),
            outcome: ToolOutcome::new(ToolOutcomeKind::Failed, summary),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
    }

    /// Closes the rows of provider-executed calls the runtime could not read back.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when an ending could not be
    /// published.
    pub fn finish_malformed_provider_tool_arguments(
        &self,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        calls: &[ToolCall],
    ) -> Result<(), LifecycleDeliveryFailedError> {
        for call in calls {
            if call.provider_result().is_none() || call.argument_integrity() != ArgumentIntegrity::MalformedJson {
                continue;
            }
            self.finish_malformed_tool_arguments(sink, registry, turn, call)?;
        }
        Ok(())
    }

    /// Closes every row still open, because the turn was stopped.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when an ending could not be
    /// published, leaving that row open for a later attempt.
    pub fn finish_tracked_cancelled(
        &mut self,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
    ) -> Result<(), LifecycleDeliveryFailedError> {
        while let Some(status) = self.tracked.last() {
            let id = status.id.clone();
            let detail = status
                .label_value
                .as_deref()
                .unwrap_or_else(|| fallback_tool_display(registry, status.tool_name.as_str()))
                .to_owned();
            if self.has_terminal(&id) || !self.record_terminal(&id) {
                self.forget(&id);
                continue;
            }
            let summary = format!("Cancelled {}", encoded_detail(&detail));
            let published = sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
                id: ToolLifecycleId::new(turn, id.clone()),
                outcome: ToolOutcome::new(ToolOutcomeKind::Cancelled, summary),
                result: None,
                result_memory: None,
                command_artifact_handle: None,
            }));
            if let Err(failure) = published {
                self.forget_terminal(&id);
                return Err(failure);
            }
            self.forget(&id);
        }
        Ok(())
    }

    /// Closes the rows of a stream that was interrupted before it ran anything.
    ///
    /// A row whose call survived the recovery keeps standing, and so does one
    /// whose tool the provider may already have run: the call did happen, so
    /// saying it did not is worse than saying nothing.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when an ending could not be
    /// published, leaving that row open for a later attempt.
    pub fn finish_unmatched_recovery_starts(
        &mut self,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        recovered_calls: &[ToolCall],
    ) -> Result<(), LifecycleDeliveryFailedError> {
        self.finish_unmatched_starts(sink, registry, turn, recovered_calls, |detail| {
            format!("Connection interrupted before {detail} ran")
        })
    }

    /// Closes the rows of calls the stream started that its answer dropped,
    /// such as the calls of a model another one took over from: nothing runs
    /// them. The same exceptions as
    /// [`Self::finish_unmatched_recovery_starts`] keep standing.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when an ending could not be
    /// published, leaving that row open for a later attempt.
    pub fn finish_dropped_starts(
        &mut self,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        answered_calls: &[ToolCall],
    ) -> Result<(), LifecycleDeliveryFailedError> {
        self.finish_unmatched_starts(sink, registry, turn, answered_calls, |detail| {
            format!("{detail} did not run: the answer dropped it")
        })
    }

    fn finish_unmatched_starts(
        &mut self,
        sink: &dyn ToolLifecycleSink,
        registry: &Registry,
        turn: TurnId,
        kept_calls: &[ToolCall],
        summary: fn(&str) -> String,
    ) -> Result<(), LifecycleDeliveryFailedError> {
        let mut index = self.tracked.len();
        while index > 0 {
            index -= 1;
            let status = &self.tracked[index];
            if status.matches_any(kept_calls)
                || stream_start_may_have_executed_at_provider(registry, status.tool_name.as_str())
            {
                continue;
            }
            let id = status.id.clone();
            let detail = status
                .label_value
                .as_deref()
                .unwrap_or_else(|| fallback_tool_display(registry, status.tool_name.as_str()))
                .to_owned();
            if self.has_terminal(&id) || !self.record_terminal(&id) {
                self.forget(&id);
                continue;
            }
            let summary = summary(&encoded_detail(&detail));
            let published = sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
                id: ToolLifecycleId::new(turn, id.clone()),
                outcome: ToolOutcome::new(ToolOutcomeKind::Failed, summary),
                result: None,
                result_memory: None,
                command_artifact_handle: None,
            }));
            if let Err(failure) = published {
                self.forget_terminal(&id);
                return Err(failure);
            }
            self.forget(&id);
        }
        Ok(())
    }

    /// The id this call already has a row under, when it has one.
    #[must_use]
    pub fn visible_id<'a>(&'a self, call: &'a ToolCall) -> Option<&'a ToolCallId> {
        if self.has(&call.id) {
            return Some(&call.id);
        }
        call.provisional_id
            .as_ref()
            .filter(|provisional_id| self.has(provisional_id))
    }

    /// Whether a row is open for this id.
    #[must_use]
    pub fn has(&self, id: &ToolCallId) -> bool {
        self.find_tracked(id).is_some()
    }

    /// Whether this call has already been settled.
    #[must_use]
    pub fn has_terminal(&self, id: &ToolCallId) -> bool {
        self.terminal_ids.iter().any(|existing| existing == id)
    }

    /// Opens a row, answering whether this call did not already have one.
    ///
    /// A call that already has a row keeps it and takes the newer label: the
    /// stream learns what a call is about after it learns that there is one.
    fn record_tracked(&mut self, id: &ToolCallId, tool_name: &ToolName, label_value: Option<&str>) -> bool {
        if let Some(index) = self.find_tracked(id) {
            if let Some(value) = label_value {
                self.tracked[index].label_value = Some(value.to_owned());
            }
            return false;
        }
        self.tracked.push(TrackedStatus {
            id: id.clone(),
            tool_name: tool_name.clone(),
            label_value: label_value.map(ToOwned::to_owned),
        });
        true
    }

    /// Claims the right to settle this call, answering whether it was unclaimed.
    fn record_terminal(&mut self, id: &ToolCallId) -> bool {
        if self.has_terminal(id) {
            return false;
        }
        self.terminal_ids.push(id.clone());
        true
    }

    fn find_tracked(&self, id: &ToolCallId) -> Option<usize> {
        self.tracked.iter().position(|status| &status.id == id)
    }

    fn forget(&mut self, id: &ToolCallId) {
        if let Some(index) = self.find_tracked(id) {
            self.tracked.swap_remove(index);
        }
    }

    /// Closes the rows of provider-executed calls the turn would not accept.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when an ending could not be
    /// published.
    pub fn finish_rejected_completions(
        &self,
        context: &StatusRowContext<'_>,
        calls: &[ToolCall],
    ) -> Result<(), LifecycleDeliveryFailedError> {
        for call in calls {
            if !self.has(&call.id) {
                continue;
            }
            finish_denied_tool_status(context, call, VisibleRow::Open, None, &DeniedStatusLabel::Failed)?;
        }
        Ok(())
    }

    /// Settles one admitted call against whatever row the stream opened for it.
    ///
    /// Answers whether this settled it. A call already settled settles once.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published, in which case the call is left unsettled so a later attempt
    /// can settle it.
    pub fn settle_admitted_call(
        &mut self,
        context: &StatusRowContext<'_>,
        call: &ToolCall,
        label: &DeniedStatusLabel,
    ) -> Result<bool, LifecycleDeliveryFailedError> {
        self.finish_denied_call(context, call, AuthoritativeStart::Withheld, None, label)
    }

    /// Closes every open row of a step that failed before its calls could run.
    ///
    /// A row that will not close is logged and left, rather than raised: the
    /// caller is already carrying the failure that stopped the step, and
    /// replacing it with a failure about drawing would lose the reason anything
    /// stopped. Every other row still closes.
    pub fn settle_failed_step(
        &mut self,
        context: &StatusRowContext<'_>,
        tracer: &Tracer,
        calls: &[ToolCall],
        failure: &str,
    ) {
        for call in calls {
            if let Err(settlement) = self.settle_admitted_call(context, call, &DeniedStatusLabel::Failed) {
                let id = call.id.as_str();
                trace_log!(
                    tracer,
                    TOOL_TRACE_SCOPE,
                    "step failure provisional settlement failed call_id={id} original_err={failure} settlement_err={settlement}"
                );
            }
        }
    }

    /// Settles one call the model was told about but that never ran.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published, in which case the call is left unsettled.
    pub fn settle_deferred_call(
        &mut self,
        context: &StatusRowContext<'_>,
        call: &ToolCall,
    ) -> Result<bool, LifecycleDeliveryFailedError> {
        self.settle(context, call, AuthoritativeStart::Withheld, None, |target| {
            finish_deferred_tool_status(context, &target.call)
        })
    }

    /// Settles one call that produced nothing.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published, in which case the call is left unsettled.
    pub fn finish_denied_call(
        &mut self,
        context: &StatusRowContext<'_>,
        call: &ToolCall,
        start: AuthoritativeStart,
        file_display_path: Option<&str>,
        label: &DeniedStatusLabel,
    ) -> Result<bool, LifecycleDeliveryFailedError> {
        self.settle(context, call, start, file_display_path, |target| {
            finish_denied_tool_status(context, &target.call, VisibleRow::Open, file_display_path, label)
        })
    }

    /// Settles one call that ran.
    ///
    /// # Errors
    ///
    /// Returns [`LifecycleDeliveryFailedError`] when the ending could not be
    /// published, in which case the call is left unsettled.
    pub fn finish_executed_call(
        &mut self,
        context: &StatusRowContext<'_>,
        call: &ToolCall,
        start: AuthoritativeStart,
        file_display_path: Option<&str>,
        executed: ExecutedRow<'_>,
    ) -> Result<bool, LifecycleDeliveryFailedError> {
        self.settle(context, call, start, file_display_path, |target| {
            finish_executed_tool_status(context, &target.call, VisibleRow::Open, file_display_path, executed)
        })
    }

    /// Claims the call, finds the row its ending belongs on, and closes it.
    ///
    /// The claim comes first so two paths racing to settle the same call
    /// cannot both close it, and it is given back whenever the ending does not
    /// happen: a call nobody managed to settle has to stay settleable.
    fn settle(
        &mut self,
        context: &StatusRowContext<'_>,
        call: &ToolCall,
        start: AuthoritativeStart,
        file_display_path: Option<&str>,
        finish: impl FnOnce(&TerminalTarget) -> Result<(), LifecycleDeliveryFailedError>,
    ) -> Result<bool, LifecycleDeliveryFailedError> {
        if !self.record_terminal(&call.id) {
            return Ok(false);
        }
        let target = match self.ensure_terminal_target(context, call, start, file_display_path) {
            Ok(Some(target)) => target,
            Ok(None) => {
                self.forget_terminal(&call.id);
                return Ok(false);
            }
            Err(failure) => {
                self.forget_terminal(&call.id);
                return Err(failure);
            }
        };
        if let Err(failure) = finish(&target) {
            self.forget_terminal(&call.id);
            return Err(failure);
        }
        if let Some(tracked_id) = target.tracked_id {
            self.forget(&tracked_id);
        }
        Ok(true)
    }

    /// The row this call's ending belongs on, when it already has one.
    ///
    /// A call the runtime has admitted is settled under its own identity whether or not
    /// the stream opened anything for it. One it has not is settled under the
    /// row the stream opened, and has nowhere to go without one.
    fn terminal_target(&self, call: &ToolCall, start: AuthoritativeStart) -> Option<TerminalTarget> {
        let visible_id = self.visible_id(call).cloned();
        if start == AuthoritativeStart::Published {
            return Some(TerminalTarget {
                call: call.clone(),
                tracked_id: visible_id,
            });
        }
        let provisional_id = visible_id?;
        let mut visible_call = call.clone();
        visible_call.id = provisional_id.clone();
        Some(TerminalTarget {
            call: visible_call,
            tracked_id: Some(provisional_id),
        })
    }

    /// The row this call's ending belongs on, opening one if it has none.
    fn ensure_terminal_target(
        &self,
        context: &StatusRowContext<'_>,
        call: &ToolCall,
        start: AuthoritativeStart,
        file_display_path: Option<&str>,
    ) -> Result<Option<TerminalTarget>, LifecycleDeliveryFailedError> {
        if let Some(target) = self.terminal_target(call, start) {
            return Ok(Some(target));
        }
        let started = start_tool_visible_lifecycle(context, self.presentation_group, call, file_display_path)?;
        Ok(started.then(|| TerminalTarget {
            call: call.clone(),
            tracked_id: None,
        }))
    }

    fn forget_terminal(&mut self, id: &ToolCallId) {
        if let Some(index) = self.terminal_ids.iter().position(|existing| existing == id) {
            self.terminal_ids.swap_remove(index);
        }
    }
}

impl TrackedStatus {
    /// What the row calls this call: what it is about, or failing that the tool.
    #[expect(dead_code, reason = "status-detail accessor retained for API parity")]
    fn detail(&self) -> &str {
        self.label_value.as_deref().unwrap_or_else(|| self.tool_name.as_str())
    }

    /// Whether one of these calls is the call this row was opened for.
    fn matches_any(&self, calls: &[ToolCall]) -> bool {
        calls
            .iter()
            .any(|call| call.id == self.id || call.provisional_id.as_ref() == Some(&self.id))
    }
}

/// The detail as a summary may carry it.
fn encoded_detail(detail: &str) -> String {
    TerminalSafe::encode(detail.as_bytes(), MAX_ENCODED_LABEL_BYTES).into_string()
}

/// What a row calls the file a mutation is about, when the call is one.
///
/// A prepared mutation already carries the path a person is shown, worked out
/// once when the mutation was built. One that is only authorized has nothing
/// but the path the model sent, so that one is encoded here: it is a string
/// from a model, and a row is a line on a terminal.
#[must_use]
pub fn file_mutation_display_path<'authority>(
    authority: &'authority ToolExecutionAuthority<'_>,
) -> Option<Cow<'authority, str>> {
    let ToolExecutionAuthority::FileMutation(mutation) = authority else {
        return None;
    };
    Some(match mutation.prepared() {
        Some(prepared) => Cow::Borrowed(prepared.display_path()),
        None => {
            Cow::Owned(TerminalSafe::encode(mutation.input().path().as_bytes(), MAX_ENCODED_LABEL_BYTES).into_string())
        }
    })
}

/// What a failed row says went wrong, beyond the fact that something did.
///
/// A call that carries its own detail says that, except in one case: a mutation
/// tool whose preflight failed writes `<tool> failed: <cause>` into the output
/// the model sees, and the row would otherwise say only `preflight failed`,
/// which tells a person nothing they can act on. The cause is lifted out of the
/// output instead, and only when it is one line, because a row is one line.
///
/// A call with no detail of its own has nothing worth saying unless it is a
/// dynamic tool: an MCP server's failure text arrives wrapped in a JSON-RPC
/// envelope nothing else unwraps, so a person would otherwise be shown the
/// wrapper or nothing at all.
#[must_use]
pub fn failure_status_detail<'result>(
    call: &ToolCall,
    result: &'result ToolExecutionResult,
    safe_result: &'result str,
    advertised_dynamic_tool_names: &[ToolName],
    declares_file_mutation: bool,
) -> Option<Cow<'result, str>> {
    if let Some(detail) = result.status_detail.as_deref() {
        let actionable = actionable_preflight_cause(call, detail, safe_result, declares_file_mutation);
        let masked = mask_secrets(actionable).into_string();
        let encoded = ProseDisplay::encode(&masked, MAX_FAILURE_DETAIL_BYTES).into_string();
        if !encoded.is_empty() {
            return Some(Cow::Owned(encoded));
        }
        return None;
    }

    if safe_result.is_empty() || !advertised_dynamic_tool_names.contains(&call.name) {
        return None;
    }

    let unwrapped = mcp_failure_envelope_text(safe_result);
    let detail = unwrapped.as_deref().unwrap_or(safe_result);
    let encoded = ProseDisplay::encode(detail, MAX_FAILURE_DETAIL_BYTES).into_string();
    (!encoded.is_empty()).then_some(Cow::Owned(encoded))
}

/// The cause behind a mutation preflight failure, or the detail as it stands.
fn actionable_preflight_cause<'result>(
    call: &ToolCall,
    detail: &'result str,
    safe_result: &'result str,
    declares_file_mutation: bool,
) -> &'result str {
    if detail != PREFLIGHT_FAILED || !declares_file_mutation {
        return detail;
    }
    let Some(cause) = safe_result
        .strip_prefix(call.name.as_str())
        .and_then(|remainder| remainder.strip_prefix(FAILURE_PREFIX))
    else {
        return detail;
    };
    if cause.is_empty() || cause.contains(['\n', '\r']) {
        return detail;
    }
    cause
}

/// The sentence inside a JSON-RPC failure envelope, when there is one.
///
/// Both halves of the envelope are looked at, because a server that could not
/// do what was asked may say so as a result whose content is an apology or as
/// an error with a message, and a person watching cares about neither
/// distinction.
fn mcp_failure_envelope_text(safe_result: &str) -> Option<String> {
    let envelope: serde_json::Value = serde_json::from_str(safe_result).ok()?;
    let payload = envelope.get("result").or_else(|| envelope.get("error"))?;

    if let Some(items) = payload.get("content").and_then(serde_json::Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(serde_json::Value::as_str)
                && !text.is_empty()
            {
                return Some(text.to_owned());
            }
        }
    }

    let message = payload.get("message").and_then(serde_json::Value::as_str)?;
    (!message.is_empty()).then(|| message.to_owned())
}

/// The name of the file a foreground command's output was captured into.
///
/// Only the name, because a surface offers it as something to open rather than
/// as a path a person reads, and only for the shape the runtime writes itself: a record
/// naming some other file is a record about something else.
#[must_use]
pub fn command_artifact_handle(command_result_json: Option<&str>) -> Option<String> {
    let record: serde_json::Value = serde_json::from_str(command_result_json?).ok()?;
    if record.get("kind").and_then(serde_json::Value::as_str)? != "foreground" {
        return None;
    }

    let output_file = record.get("output_file").and_then(serde_json::Value::as_str)?;
    let handle = output_file.rsplit('/').next()?;
    let looks_like_a_capture = handle.starts_with("trogonai-command-")
        && handle.ends_with(".log")
        && !handle.ends_with(".stdout.log")
        && !handle.ends_with(".stderr.log");

    looks_like_a_capture.then(|| handle.to_owned())
}

/// Appends a subagent status line beneath the request row when a renderer is available.
#[must_use]
pub fn rendered_subagent_summary(
    context: &StatusRowContext<'_>,
    base: &str,
    status: &trogonai_harness_types::SubagentStatus,
) -> String {
    let Some(renderer) = context.subagent_status_renderer else {
        return base.to_owned();
    };
    let mut buf = [0_u8; 256];
    let status_line = renderer.render(&mut buf, status);
    if status_line.is_empty() {
        return base.to_owned();
    }
    format!("{base}\n  {status_line}")
}

/// What a finished web search cost, appended to the row it finished.
#[must_use]
pub fn format_web_search_completion(base: &str, completion: WebSearchCompletion) -> String {
    let plural = if completion.searches == 1 { "" } else { "es" };
    let searches = completion.searches;
    let milliseconds = completion.duration.as_millis();
    format!("{base} \x1b[38;5;245m| {searches} search{plural} | {milliseconds}ms\x1b[0m")
}

/// What a finished web fetch got, appended to the row it finished.
///
/// The status is written only when the server answered.
#[must_use]
pub fn format_web_fetch_completion(base: &str, completion: &WebFetchCompletion) -> String {
    let cache = if completion.cache_hit { "cache hit" } else { "fetched" };
    let artifact = match completion.artifact_state {
        WebFetchArtifactState::None => "",
        WebFetchArtifactState::Stored => " | artifact stored",
        WebFetchArtifactState::Unavailable => " | artifact unavailable",
    };
    let status = completion
        .status
        .map_or_else(String::new, |status| format!("HTTP {status} | "));
    let url = completion.url.as_str();
    let bytes = completion.bytes;
    let milliseconds = completion.duration.as_millis();
    format!("{base} \x1b[38;5;245m| {url} | {bytes} bytes | {status}{milliseconds}ms | {cache}{artifact}\x1b[0m")
}

/// A row with the size of the change it made written after it.
///
/// A surface that colours added and removed counts its own way says so; one
/// that does not gets the neutral accent, which is what an empty style means.
#[must_use]
pub fn format_tool_status_with_stats(
    base: &str,
    additions: usize,
    deletions: usize,
    markers: &DiffMarkerStyles,
) -> String {
    const ACCENT: &str = "\x1b[38;5;252m";
    const DIM: &str = "\x1b[38;5;245m";
    const RESET: &str = "\x1b[0m";

    let added = if markers.added.is_empty() {
        ACCENT
    } else {
        markers.added.as_str()
    };
    let removed = if markers.removed.is_empty() {
        ACCENT
    } else {
        markers.removed.as_str()
    };

    match (additions, deletions) {
        (0, 0) => base.to_owned(),
        (0, _) => format!("{base} {removed}-{deletions}{RESET}"),
        (_, 0) => format!("{base} {added}+{additions}{RESET}"),
        _ => {
            format!("{base} {added}+{additions}{RESET} {DIM}/{RESET} {removed}-{deletions}{RESET}")
        }
    }
}

/// What a tool call's status row is made to say.
///
/// They are one trait because no surface has ever been able to say what a call is doing without
/// also being able to say how it ended.
///
/// None of the three can fail.
pub trait ToolActionDescriber {
    /// What a call that is starting is doing.
    fn describe(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String;

    /// What a call that finished did.
    fn describe_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String;

    /// What a call that produced nothing was going to do, under this word.
    fn describe_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String;
}

/// Why a row is closing with nothing to show, and the word it closes under.
///
/// The two special words are variants here and the comparison is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeniedStatusLabel {
    /// Somebody stopped it before it ran.
    Cancelled,
    /// It was stopped after it was dispatched, so it may have run.
    Unknown,
    /// It ran and failed.
    Failed,
    /// A permission decision stopped it, under the reason given.
    Denied(String),
}

impl DeniedStatusLabel {
    /// The word the row closes under.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::Cancelled => "Cancelled",
            Self::Unknown => "May have executed",
            Self::Failed => "Failed",
            Self::Denied(reason) => reason,
        }
    }

    /// How the row ended.
    #[must_use]
    pub const fn outcome_kind(&self) -> ToolOutcomeKind {
        match self {
            Self::Cancelled => ToolOutcomeKind::Cancelled,
            Self::Unknown => ToolOutcomeKind::Unknown,
            Self::Failed => ToolOutcomeKind::Failed,
            Self::Denied(_) => ToolOutcomeKind::Denied,
        }
    }
}

/// Whether the call has a row to close at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleRow {
    /// One was opened and is still standing.
    Open,
    /// None was ever opened, so there is nothing to close.
    Never,
}

/// One call's row, and whether it is still waiting to be opened.
///
/// A tool that holds its row back until permission is answered still owes the person a row when
/// the call is settled without ever running, so the reason the row was held back travels with
/// the row itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallRow {
    open: bool,
    held_back: bool,
}

impl CallRow {
    /// A row for a call that opened one as soon as it was reached.
    #[must_use]
    pub const fn opened() -> Self {
        Self {
            open: true,
            held_back: false,
        }
    }

    /// A row a tool is holding back, for one of the two reasons it may.
    #[must_use]
    pub const fn held_back(is_file_mutation: bool, defers_auto_command_notice: bool) -> Self {
        Self {
            open: false,
            held_back: is_file_mutation || defers_auto_command_notice,
        }
    }

    /// Whether a row is standing.
    #[must_use]
    pub const fn visible(self) -> VisibleRow {
        if self.open { VisibleRow::Open } else { VisibleRow::Never }
    }

    /// Whether a row held back until now is opened before the call is settled.
    #[must_use]
    pub const fn opens_late(self) -> bool {
        !self.open && self.held_back
    }

    /// Records that the row has been opened.
    pub const fn opens(&mut self) {
        self.open = true;
    }
}

/// Whether the runtime has already opened the row it opens once it admits a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthoritativeStart {
    /// It has, so the call is settled under its own identity.
    Published,
    /// It has not, so the call is settled under whatever the stream opened.
    Withheld,
}

/// Where one call's status row is published, and what it is made to say.
#[derive(Clone, Copy)]
pub struct StatusRowContext<'turn> {
    /// Where the row goes.
    pub sink: &'turn dyn ToolLifecycleSink,
    /// What the row says.
    pub describer: &'turn dyn ToolActionDescriber,
    /// The tools, for what kind of activity a call is.
    pub registry: &'turn Registry,
    /// The turn the row belongs to.
    pub turn: TurnId,
    /// The dynamic tools the model was shown.
    pub advertised_dynamic_tool_names: &'turn [ToolName],
    /// The accents a change's counts are drawn in.
    pub diff_markers: &'turn DiffMarkerStyles,
    /// Formats live subagent status lines when present.
    pub subagent_status_renderer: Option<&'turn dyn trogonai_harness_types::SubagentStatusRenderer>,
}

/// Everything a row shows about a call that ran.
pub struct ExecutedRow<'result> {
    /// What the call produced.
    pub result: &'result ToolExecutionResult,
    /// The result as the transcript may carry it.
    pub safe_result: &'result str,
    /// What the transcript stops saying about the result.
    pub result_memory: ToolResultMemory,
    /// The change the call made, when it made one.
    pub diff_entry: Option<&'result DiffEntryPayload>,
}

/// Opens the row the runtime shows once it has admitted a call.
///
/// Answers whether a row was opened. A call that asks the person a question
/// gets none: the question is the row.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the row could not be published. A
/// progress line that fails to follow leaves the row standing, because the row
/// is what the person is waiting for.
pub fn start_tool_visible_lifecycle(
    context: &StatusRowContext<'_>,
    presentation_group: Option<ToolPresentationGroupId>,
    call: &ToolCall,
    file_display_path: Option<&str>,
) -> Result<bool, LifecycleDeliveryFailedError> {
    let activity_kind = activity_kind_for_call(context.registry, call);
    if activity_kind == ToolActivityKind::Ask {
        return Ok(false);
    }
    let activity_line = context
        .describer
        .describe(call, file_display_path, context.advertised_dynamic_tool_names);
    context
        .sink
        .push(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: ToolLifecycleId::new(context.turn, call.id.clone()),
            presentation_group,
            reconciles: call.provisional_id.clone(),
            tool_name: call.name.clone(),
            activity_kind,
            arguments_json: Some(mask_secrets(&call.arguments_json).into_string()),
            place_after_current_transcript: false,
            resolved_display_target: call.resolved_display_target.clone(),
        }))?;
    let _ = context.sink.push(ToolLifecycleEvent::Progress {
        id: ToolLifecycleId::new(context.turn, call.id.clone()),
        text: activity_line,
    });
    Ok(true)
}

/// Closes a row for a call that produced nothing.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the ending could not be published.
pub fn finish_denied_tool_status(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    row: VisibleRow,
    file_display_path: Option<&str>,
    label: &DeniedStatusLabel,
) -> Result<(), LifecycleDeliveryFailedError> {
    finish_denied_tool_status_internal(context, call, row, file_display_path, label)
}

/// Closes a row for a call the model was told about but that never ran.
fn finish_deferred_tool_status(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
) -> Result<(), LifecycleDeliveryFailedError> {
    let line = context.describer.describe_denied(
        call,
        None,
        ToolDeferral::ContextChanged.status_label().unwrap_or_default(),
        context.advertised_dynamic_tool_names,
    );
    context.sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
        id: ToolLifecycleId::new(context.turn, call.id.clone()),
        outcome: ToolOutcome::new(ToolOutcomeKind::Deferred, line),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    }))
}

fn finish_denied_tool_status_internal(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    row: VisibleRow,
    file_display_path: Option<&str>,
    label: &DeniedStatusLabel,
) -> Result<(), LifecycleDeliveryFailedError> {
    if row == VisibleRow::Never {
        return Ok(());
    }
    let denied_line = context.describer.describe_denied(
        call,
        file_display_path,
        label.text(),
        context.advertised_dynamic_tool_names,
    );
    context.sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
        id: ToolLifecycleId::new(context.turn, call.id.clone()),
        outcome: ToolOutcome::new(label.outcome_kind(), denied_line),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    }))
}

/// What a row closes as when process presentation overrides success or failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcomeDecision {
    /// How the row ended.
    pub outcome: ToolOutcomeKind,
    /// The word the row closes under.
    pub label: String,
    /// What else the row says, when the label alone is not enough.
    pub detail: Option<String>,
}

/// The label a row uses when it has nothing more specific to show.
#[must_use]
pub fn fallback_tool_display<'a>(registry: &Registry, tool_name: &'a str) -> &'a str {
    if is_provider_search_alias(tool_name) {
        return "web search";
    }
    let lookup_name = if tool_name == SHELL_CALL_ALIAS {
        SHELL_TOOL_NAME
    } else {
        tool_name
    };
    if ToolName::new(lookup_name)
        .ok()
        .is_some_and(|name| registry.get(&name).is_some())
    {
        "tool call"
    } else {
        tool_name
    }
}

/// What a settled row shows as the result text.
#[must_use]
pub fn presented_tool_result(call: &ToolCall, activity_kind: ToolActivityKind, safe_result: &str) -> String {
    if activity_kind != ToolActivityKind::Command || call.name.as_str() != SHELL_TOOL_NAME {
        return safe_result.to_owned();
    }
    model_output_delta(safe_result.as_bytes())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_else(|| safe_result.to_owned())
}

/// What a command row closes as from how the process ended.
#[must_use]
pub fn command_outcome_decision(presentation: CommandProcessOutcome) -> ToolOutcomeDecision {
    match presentation {
        CommandProcessOutcome::Exited { code: 0 } => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Completed,
            label: "Ran".to_owned(),
            detail: None,
        },
        CommandProcessOutcome::Exited { code } => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: format!("Exited {code}"),
            detail: None,
        },
        CommandProcessOutcome::Signaled { signal } => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: format!("Signaled {signal}"),
            detail: None,
        },
        CommandProcessOutcome::TimedOut => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: "Timed out".to_owned(),
            detail: None,
        },
        CommandProcessOutcome::OutputCaptureFailed => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: "Output capture failed".to_owned(),
            detail: None,
        },
    }
}

/// What a shell row closes as from how the terminal action ended.
#[must_use]
pub fn terminal_action_outcome_decision(presentation: TerminalActionPresentation) -> ToolOutcomeDecision {
    match presentation {
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Started) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Completed,
            label: "Started".to_owned(),
            detail: None,
        },
        TerminalActionPresentation::Returned(TerminalReturnPresentation::ConditionMet) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Completed,
            label: "Condition met for".to_owned(),
            detail: None,
        },
        TerminalActionPresentation::Returned(TerminalReturnPresentation::SafetyCeiling) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Completed,
            label: "Wait limit reached for".to_owned(),
            detail: None,
        },
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Cancelled) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Cancelled,
            label: "Cancelled".to_owned(),
            detail: None,
        },
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Exited { code: 0 }) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Completed,
            label: "Exited 0".to_owned(),
            detail: None,
        },
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Exited { code }) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: format!("Exited {code}"),
            detail: None,
        },
        TerminalActionPresentation::Returned(TerminalReturnPresentation::Signaled { signal }) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: format!("Terminated by signal {signal}"),
            detail: None,
        },
        TerminalActionPresentation::Failed(TerminalFailurePresentation::Cancelled) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Cancelled,
            label: "Cancelled".to_owned(),
            detail: None,
        },
        TerminalActionPresentation::Failed(failed) => ToolOutcomeDecision {
            outcome: ToolOutcomeKind::Failed,
            label: "Failed".to_owned(),
            detail: Some(failed.detail().to_owned()),
        },
    }
}

/// Refreshes a finished subagent's row while its siblings are still running.
///
/// Publishes progress, never a terminal: the row's ending still comes from
/// the group's ordered settlement. Returns whether the call was a subagent.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the progress could not be published.
pub fn publish_subagent_completion_preview(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    result: &ToolExecutionResult,
) -> Result<bool, LifecycleDeliveryFailedError> {
    if call.name.as_str() != "subagent" {
        return Ok(false);
    }
    let base_line = match subagent_status_line(call, &result.model_output) {
        Some(line) => format!("\u{25cf} {line}"),
        None if result.status == ToolExecutionStatus::Success => {
            context
                .describer
                .describe_completed(call, None, context.advertised_dynamic_tool_names)
        }
        None => context.describer.describe_denied(
            call,
            None,
            subagent_failure_label(call, &result.model_output),
            context.advertised_dynamic_tool_names,
        ),
    };
    let text = match result.subagent_completion.as_ref() {
        Some(status) => rendered_subagent_summary(context, &base_line, status),
        None => base_line,
    };
    context.sink.push(ToolLifecycleEvent::Progress {
        id: ToolLifecycleId::new(context.turn, call.id.clone()),
        text,
    })?;
    Ok(true)
}

/// Closes a row for a call that ran.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the ending could not be published.
pub fn finish_executed_tool_status(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    row: VisibleRow,
    file_display_path: Option<&str>,
    executed: ExecutedRow<'_>,
) -> Result<(), LifecycleDeliveryFailedError> {
    if row == VisibleRow::Never {
        return Ok(());
    }
    let ExecutedRow {
        result,
        safe_result,
        result_memory,
        diff_entry,
    } = executed;
    let activity_kind = activity_kind_for_call(context.registry, call);
    let command_decision = (activity_kind == ToolActivityKind::Command)
        .then(|| result_memory.command_process())
        .flatten()
        .map(command_outcome_decision);
    let terminal_action_decision = (call.name.as_str() == SHELL_TOOL_NAME)
        .then(|| result_memory.terminal_action())
        .flatten()
        .map(terminal_action_outcome_decision);
    let outcome_decision = command_decision.or(terminal_action_decision);
    // One label for a call that did not succeed carries both the row's word
    // and how it ended, so the two cannot disagree.
    let failure_label = (result.status != ToolExecutionStatus::Success).then(|| {
        if result.was_denied() {
            DeniedStatusLabel::Denied(permission_denied_status_label(DenialReason::PolicyDenied).to_owned())
        } else {
            DeniedStatusLabel::Failed
        }
    });
    let base_line = if let Some(line) = subagent_status_line(call, &result.model_output) {
        line
    } else if let Some(decision) = &outcome_decision {
        let base = context.describer.describe_denied(
            call,
            file_display_path,
            &decision.label,
            context.advertised_dynamic_tool_names,
        );
        match &decision.detail {
            Some(detail) if !detail.is_empty() => format!("{base}: {detail}"),
            _ => base,
        }
    } else if let Some(label) = &failure_label {
        executed_failure_line(context, call, file_display_path, result, safe_result, label.text())
    } else {
        executed_success_line(context, call, file_display_path, result)
    };
    let summary_line = match (
        &result.web_fetch_completion,
        result.web_search_completion,
        result.subagent_completion.as_ref(),
    ) {
        (Some(completion), _, _) => format_web_fetch_completion(&base_line, completion),
        (None, Some(completion), _) => format_web_search_completion(&base_line, completion),
        (None, None, Some(status)) => rendered_subagent_summary(context, &base_line, status),
        (None, None, None) => base_line,
    };
    let line = match diff_entry {
        Some(payload) => format_tool_status_with_stats(
            &summary_line,
            payload.additions as usize,
            payload.deletions as usize,
            context.diff_markers,
        ),
        None => summary_line,
    };
    let shell_command = activity_kind == ToolActivityKind::Command && call.name.as_str() == SHELL_TOOL_NAME;
    let presentation_source = if shell_command {
        &result.model_output
    } else {
        safe_result
    };
    let presentation_result = presented_tool_result(call, activity_kind, presentation_source);
    let mut presentation_memory = result_memory.clone();
    if shell_command {
        presentation_memory = presentation_memory.stored(String::new(), presentation_result.clone());
    }
    let outcome_kind = outcome_decision.as_ref().map_or_else(
        || {
            failure_label
                .as_ref()
                .map_or(ToolOutcomeKind::Completed, DeniedStatusLabel::outcome_kind)
        },
        |decision| decision.outcome,
    );
    context.sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
        id: ToolLifecycleId::new(context.turn, call.id.clone()),
        outcome: ToolOutcome::new(outcome_kind, line),
        result: Some(presentation_result),
        result_memory: Some(presentation_memory),
        command_artifact_handle: (activity_kind == ToolActivityKind::Command && !shell_command)
            .then(|| command_artifact_handle(result.command_result_json.as_deref()))
            .flatten(),
    }))
}

/// What a row says about a call that did what it was asked.
///
/// A mutation that changed nothing says so in its own words: describing it as
/// a write would be describing something that did not happen.
fn executed_success_line(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    file_display_path: Option<&str>,
    result: &ToolExecutionResult,
) -> String {
    if context.registry.declares_file_mutation(&call.name) && result_is_noop(&result.model_output) {
        return result.model_output.clone();
    }
    context
        .describer
        .describe_completed(call, file_display_path, context.advertised_dynamic_tool_names)
}

/// What a row says about a call that did not do what it was asked.
fn executed_failure_line(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    file_display_path: Option<&str>,
    result: &ToolExecutionResult,
    safe_result: &str,
    label: &str,
) -> String {
    let base = context
        .describer
        .describe_denied(call, file_display_path, label, context.advertised_dynamic_tool_names);
    if call.name.as_str() == SHELL_TOOL_NAME
        && let Some(correction) = FieldCorrection::inspect(safe_result)
    {
        let count = correction.invalid_field_count();
        let plural = if count == 1 { "" } else { "s" };
        return format!("{base} · {count} invalid field{plural}");
    }
    let Some(detail) = failure_status_detail(
        call,
        result,
        safe_result,
        context.advertised_dynamic_tool_names,
        context.registry.declares_file_mutation(&call.name),
    ) else {
        return base;
    };
    if detail.is_empty() {
        return base;
    }
    format!("{base}: {detail}")
}

/// Closes a row for a call whose file change was committed.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the ending could not be published.
pub fn finish_committed_file_status(
    context: &StatusRowContext<'_>,
    call: &ToolCall,
    row: VisibleRow,
    file_display_path: Option<&str>,
    change: PreviewSummary,
) -> Result<(), LifecycleDeliveryFailedError> {
    if row == VisibleRow::Never {
        return Ok(());
    }
    let base_line =
        context
            .describer
            .describe_completed(call, file_display_path, context.advertised_dynamic_tool_names);
    let line = format_tool_status_with_stats(&base_line, change.additions, change.deletions, context.diff_markers);
    context.sink.push(ToolLifecycleEvent::Terminal(FinishedTool {
        id: ToolLifecycleId::new(context.turn, call.id.clone()),
        outcome: ToolOutcome::new(ToolOutcomeKind::Completed, line),
        result: None,
        result_memory: None,
        command_artifact_handle: None,
    }))
}

#[cfg(test)]
mod tests;
