use std::collections::{HashMap, HashSet};
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogonai_harness_host::journal::JournalSequence;
use trogonai_harness_session::durable_state_codec::{parse_recovery_checkpoint, recovery_checkpoint_json};
use trogonai_harness_session::durable_turn::{durable_turn_json, parse_durable_tool_call, parse_durable_turn};
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{IssuedCallId, ModelId, Provenance, ToolCall, ToolCallId, ToolName};

use super::state::{interrupted, validate_checkpoint};
use super::{
    AcceptedInput, InputDisposition, InputKind, JournalError, JournalEvent, JournalInputId, JournalProgress,
    JournalState, JournalToolResult, JournalTurnId, MAX_EVENT_BYTES, MAX_INPUTS, OpenTurn,
};
use crate::external_work::ExternalOperation;

use crate::portable_journal::constants::{
    EXTERNAL_VERSION, FORMS, LEGACY_WRITER_EPOCH_OFFSET, PLAIN_VERSION, PROJECTION_COMBINED_VERSION, RESULT_VERSION,
    SCRIPT_CHANGE_OFFSET, SCRIPT_COMMAND_OFFSET, SCRIPT_VERSION, SUBSCRIPTION_VERSION, USAGE_VERSION,
    WRITER_EPOCH_OFFSET,
};

const fn writer_version(version: u64) -> u64 {
    WRITER_EPOCH_OFFSET + version
}

/// The semantic version, at most `maximum`, that `version` encodes in the band
/// starting at `offset`.
fn in_band(version: u64, offset: u64, maximum: u64) -> Option<u64> {
    version
        .checked_sub(offset)
        .filter(|semantic| (PLAIN_VERSION..=maximum).contains(semantic))
}

/// The inline version a by-reference record stands for, or `None` for any
/// other record.
fn inline_of_reference(version: u64) -> Option<u64> {
    FORMS.into_iter().find_map(|(inline, reference)| {
        in_band(version, reference, PROJECTION_COMBINED_VERSION).map(|semantic| inline + semantic)
    })
}

/// Moves a current-writer version into the by-reference band of its form.
fn to_reference(version: u64) -> Result<u64, JournalError> {
    FORMS
        .into_iter()
        .find_map(|(inline, reference)| {
            in_band(version, inline, PROJECTION_COMBINED_VERSION).map(|semantic| reference + semantic)
        })
        .ok_or(JournalError::Invalid)
}

/// Which changes of a code-mode program a record is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScriptChangeForm {
    /// Changes to files alone.
    Files,
    /// Commands, and maybe files too.
    Commands,
}

impl ScriptChangeForm {
    const fn offset(self) -> u64 {
        match self {
            Self::Files => SCRIPT_CHANGE_OFFSET,
            Self::Commands => SCRIPT_COMMAND_OFFSET,
        }
    }

    /// The form `event` is written in, or `None` for one about no change.
    ///
    /// The ending of a command that never ran looks like a file change's. Its
    /// start came first and was written as a command's, so a reader that does
    /// not know commands has already stopped there.
    fn of(event: &JournalEvent) -> Option<Self> {
        let commands = match event {
            JournalEvent::ScriptChangeStarted(start) => start.change.is_command(),
            JournalEvent::ScriptChangeEnded(end) => end.ending.is_a_commands(),
            JournalEvent::ScriptDiverged(_) => false,
            _ => return None,
        };
        Some(if commands { Self::Commands } else { Self::Files })
    }
}

/// The form and semantic version of a record about a code-mode program's
/// changes, or `None` for any other record.
fn script_change_semantic(version: u64) -> Option<(ScriptChangeForm, u64)> {
    [ScriptChangeForm::Files, ScriptChangeForm::Commands]
        .into_iter()
        .find_map(|form| in_band(version, form.offset(), PROJECTION_COMBINED_VERSION).map(|semantic| (form, semantic)))
}

fn semantic_version(version: u64, maximum: u64) -> Result<u64, JournalError> {
    [0, LEGACY_WRITER_EPOCH_OFFSET, WRITER_EPOCH_OFFSET]
        .into_iter()
        .find_map(|offset| in_band(version, offset, maximum))
        .ok_or(JournalError::UnsupportedVersion)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventWire {
    v: u64,
    seq: JournalSequence,
    turn: NonZeroU64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<JournalInputId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<ModelId>,
    #[serde(rename = "turnId", default, skip_serializing_if = "Option::is_none")]
    turn_id: Option<JournalTurnId>,
}

pub(super) fn encode_event(
    sequence: JournalSequence,
    turn: NonZeroU64,
    event: &JournalEvent,
) -> Result<Vec<u8>, JournalError> {
    encode_event_with_images(sequence, turn, event, &[])
}

pub(super) fn encode_event_with_images(
    sequence: JournalSequence,
    turn: NonZeroU64,
    event: &JournalEvent,
    images: &[Vec<JournalToolResult>],
) -> Result<Vec<u8>, JournalError> {
    let wire = event_wire(sequence, turn, event, images)?;
    let bytes = bounded_json(&wire)?;
    if decode_event(&bytes)?.2 != durable_form(event) {
        return Err(JournalError::Invalid);
    }
    Ok(bytes)
}

/// Encodes a history replacement by reference: each turn becomes a blob and
/// the event names their digests, so a rewrite of any size is a small event
/// whose kept turns are usually stored already.
pub(super) fn encode_history_replaced_by_reference(
    sequence: JournalSequence,
    turn: NonZeroU64,
    event: &JournalEvent,
    images: &[Vec<JournalToolResult>],
) -> Result<ReferenceRecord, JournalError> {
    let mut wire = event_wire(sequence, turn, event, images)?;
    let Some(Value::Array(turns)) = wire.data.take() else {
        return Err(JournalError::Invalid);
    };
    let (refs, blobs) = to_blobs(&turns)?;
    wire.data = Some(Value::Array(refs));
    wire.v = to_reference(wire.v)?;
    let record = ReferenceRecord {
        bytes: bounded_json(&wire)?,
        blobs,
    };
    let lookup = record.lookup();
    let (_, _, decoded, _) = ParsedEvent::parse(&record.bytes)?.decode(|digest| lookup.get(digest).copied())?;
    if decoded != durable_form(event) {
        return Err(JournalError::Invalid);
    }
    Ok(record)
}

fn event_wire(
    sequence: JournalSequence,
    turn: NonZeroU64,
    event: &JournalEvent,
    images: &[Vec<JournalToolResult>],
) -> Result<EventWire, JournalError> {
    if !images.is_empty() {
        let expected = match event {
            JournalEvent::TurnProgress(_) | JournalEvent::TurnCommitted(_) => 1,
            JournalEvent::HistoryReplaced(history) => history.len(),
            _ => 0,
        };
        if images.len() != expected {
            return Err(JournalError::Invalid);
        }
    }
    let (kind, data) = match event {
        JournalEvent::SubscriptionChanged(change) => (
            "subscription_changed",
            Some(serde_json::to_value(change).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ExternalDispatchChanged(transition) => (
            "external_dispatch",
            Some(serde_json::to_value(transition).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ExternalOperationRegistered(registration) => (
            "external_registered",
            Some(serde_json::to_value(registration).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ExternalResultAccepted(delivery) => (
            "external_accepted",
            Some(serde_json::to_value(delivery).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ExternalResultApplied(receipt) => (
            "external_applied",
            Some(serde_json::to_value(receipt).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ReplyUsage(reply) => (
            "reply_usage",
            Some(serde_json::to_value(reply).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::TurnCommitted(turn) => ("turn_committed", Some(durable_turn_json(turn))),
        JournalEvent::TurnProgress(progress) => ("turn_progress", Some(recovery_checkpoint_json(&progress.checkpoint))),
        JournalEvent::ToolRerun(id) => (
            "tool_rerun",
            Some(serde_json::to_value(id).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ToolIntent(calls) => ("tool_intent", Some(calls_json(calls)?)),
        JournalEvent::TurnProgressCleared => ("turn_progress_cleared", None),
        JournalEvent::ContextCompacted(replacement) => (
            "history_replaced",
            Some(serde_json::to_value(replacement).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::HistoryReplaced(history) => (
            "history_replaced",
            Some(history.iter().map(durable_turn_json).collect()),
        ),
        JournalEvent::InputAccepted(input) => (
            "input_accepted",
            Some(serde_json::to_value(input).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::InputWithdrawn(id) => (
            "input_withdrawn",
            Some(serde_json::to_value(WithdrawnPayload { id }).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::TurnYielded => ("turn_yielded", None),
        JournalEvent::ToolResult(result) => (
            "tool_result",
            Some(serde_json::to_value(result.named()).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ScriptStarted(start) => (
            "script_started",
            Some(serde_json::to_value(start).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ScriptAnswered(answer) => (
            "script_answered",
            Some(serde_json::to_value(answer).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ScriptChangeStarted(start) => (
            "script_change_started",
            Some(serde_json::to_value(start).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ScriptChangeEnded(end) => (
            "script_change_ended",
            Some(serde_json::to_value(end).map_err(|_| JournalError::Invalid)?),
        ),
        JournalEvent::ScriptDiverged(divergence) => (
            "script_diverged",
            Some(serde_json::to_value(divergence).map_err(|_| JournalError::Invalid)?),
        ),
    };
    let data = match event {
        JournalEvent::TurnProgress(_) | JournalEvent::TurnCommitted(_) => Some(super::images::wrap(
            data.ok_or(JournalError::Invalid)?,
            images.first().map_or(&[], Vec::as_slice),
        )),
        JournalEvent::HistoryReplaced(_) => Some(Value::Array(
            data.ok_or(JournalError::Invalid)?
                .as_array()
                .ok_or(JournalError::Invalid)?
                .iter()
                .enumerate()
                .map(|(index, value)| super::images::wrap(value.clone(), images.get(index).map_or(&[], Vec::as_slice)))
                .collect(),
        )),
        _ if images.is_empty() => data,
        _ => return Err(JournalError::Invalid),
    };
    let version = if let Some(form) = ScriptChangeForm::of(event) {
        form.offset() + SCRIPT_VERSION
    } else {
        writer_version(if requires_subscription_version(event) {
            SUBSCRIPTION_VERSION
        } else if matches!(
            event,
            JournalEvent::ContextCompacted(_)
                | JournalEvent::ExternalDispatchChanged(_)
                | JournalEvent::ExternalOperationRegistered(_)
                | JournalEvent::ExternalResultAccepted(_)
                | JournalEvent::ExternalResultApplied(_)
        ) {
            EXTERNAL_VERSION
        } else if matches!(event, JournalEvent::ScriptStarted(_) | JournalEvent::ScriptAnswered(_)) {
            SCRIPT_VERSION
        } else if matches!(event, JournalEvent::ReplyUsage(_)) {
            USAGE_VERSION
        } else if matches!(event, JournalEvent::ToolResult(_)) {
            RESULT_VERSION
        } else {
            PLAIN_VERSION
        })
    };
    let mut wire = EventWire {
        v: version,
        seq: sequence,
        turn,
        kind: kind.to_owned(),
        data,
        inputs: Vec::new(),
        model: None,
        turn_id: None,
    };
    if let JournalEvent::TurnProgress(progress) = event {
        wire.inputs = progress.placed.clone();
        wire.model = progress.model.clone();
        wire.turn_id = progress.turn_id.clone();
    }
    Ok(wire)
}

/// What an event keeps once written: inline tool images are not part of the
/// durable form of a checkpoint or a committed turn, so they are recorded by
/// the result event that carried them.
pub(super) fn durable_form(event: &JournalEvent) -> JournalEvent {
    match event {
        JournalEvent::TurnProgress(progress) => {
            let mut progress = progress.clone();
            without_images(&mut progress.checkpoint.execution);
            JournalEvent::TurnProgress(progress)
        }
        JournalEvent::TurnCommitted(turn) => JournalEvent::TurnCommitted(turn_without_images(turn)),
        JournalEvent::HistoryReplaced(history) => {
            JournalEvent::HistoryReplaced(history.iter().map(turn_without_images).collect())
        }
        _ => event.clone(),
    }
}

fn turn_without_images(turn: &HistoryTurn) -> HistoryTurn {
    let mut turn = turn.clone();
    if let Some(execution) = turn.execution_mut() {
        without_images(execution);
    }
    turn
}

pub(super) fn without_images(execution: &mut trogonai_harness_types::ExecutionMemory) {
    for step in &mut execution.tool_steps {
        for result in &mut step.tool_results {
            if !result.memory.images().is_empty() {
                result.memory = result.memory.clone().carrying(Vec::new());
            }
        }
    }
}

/// A decoded event: its position, turn, payload, and any images it carried.
pub(super) type DecodedEvent = (
    JournalSequence,
    NonZeroU64,
    JournalEvent,
    Option<super::images::EventImages>,
);

/// Decodes an inline event; a by-reference event needs [`ParsedEvent`] and its blobs.
pub(super) fn decode_event(bytes: &[u8]) -> Result<(JournalSequence, NonZeroU64, JournalEvent), JournalError> {
    let (sequence, turn, event, _) = ParsedEvent::parse(bytes)?.decode(|_| None)?;
    Ok((sequence, turn, event))
}

/// An event parsed once: the blobs it names, then the event they complete.
pub(super) struct ParsedEvent {
    wire: EventWire,
    digests: Vec<ContentHash>,
}

impl ParsedEvent {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, JournalError> {
        check_size(bytes)?;
        let wire: EventWire = strict_decode(bytes)?;
        let digests = match inline_of_reference(wire.v) {
            None => Vec::new(),
            // Only history replacements are written by reference; for any other
            // kind the band is a future encoding this reader does not know.
            Some(_) if wire.kind != "history_replaced" => {
                return Err(JournalError::UnsupportedVersion);
            }
            Some(_) => match &wire.data {
                Some(Value::Array(entries)) => digests_of(entries)?,
                _ => return Err(JournalError::Invalid),
            },
        };
        Ok(Self { wire, digests })
    }

    /// The turn blobs this event names; empty for an inline event.
    pub(super) fn digests(&self) -> &[ContentHash] {
        &self.digests
    }

    pub(super) fn decode<'a>(
        self,
        blob: impl Fn(&ContentHash) -> Option<&'a [u8]>,
    ) -> Result<DecodedEvent, JournalError> {
        let mut wire = self.wire;
        if let Some(inline) = inline_of_reference(wire.v) {
            wire.data = Some(Value::Array(resolve(&self.digests, blob)?));
            wire.v = inline;
        }
        decode_event_wire(wire)
    }
}

fn decode_event_wire(mut wire: EventWire) -> Result<DecodedEvent, JournalError> {
    let has_image_values = wire.v > WRITER_EPOCH_OFFSET;
    let form = script_change_semantic(wire.v).map(|(form, _)| form);
    let about_script_changes = form.is_some();
    wire.v = match script_change_semantic(wire.v) {
        Some((_, SCRIPT_VERSION)) => SCRIPT_VERSION,
        Some(_) => return Err(JournalError::UnsupportedVersion),
        None => semantic_version(wire.v, SCRIPT_VERSION)?,
    };
    if about_script_changes
        != matches!(
            wire.kind.as_str(),
            "script_change_started" | "script_change_ended" | "script_diverged"
        )
    {
        return Err(JournalError::Invalid);
    }
    if !about_script_changes
        && (wire.v == SCRIPT_VERSION) != matches!(wire.kind.as_str(), "script_started" | "script_answered")
    {
        return Err(JournalError::Invalid);
    }
    if (wire.v == SUBSCRIPTION_VERSION)
        && !matches!(
            wire.kind.as_str(),
            "subscription_changed" | "turn_progress" | "turn_committed" | "history_replaced"
        )
        || (wire.v == RESULT_VERSION) != (wire.kind == "tool_result")
        || (wire.v == USAGE_VERSION) != (wire.kind == "reply_usage")
        || (wire.v == EXTERNAL_VERSION)
            != (matches!(
                wire.kind.as_str(),
                "external_registered" | "external_accepted" | "external_applied" | "external_dispatch"
            ) || (wire.kind == "history_replaced" && wire.v == EXTERNAL_VERSION))
    {
        return Err(JournalError::Invalid);
    }
    if wire.seq.get() == 0 {
        return Err(JournalError::Order);
    }
    if wire.kind != "turn_progress" && (!wire.inputs.is_empty() || wire.model.is_some() || wire.turn_id.is_some()) {
        return Err(JournalError::Invalid);
    }
    let mut images = None;
    if has_image_values {
        match wire.kind.as_str() {
            "turn_progress" | "turn_committed" => {
                let (value, retained) = super::images::unwrap(wire.data.as_ref().ok_or(JournalError::Invalid)?)?;
                wire.data = Some(value);
                images = Some(vec![retained]);
            }
            "history_replaced" if wire.v != EXTERNAL_VERSION => {
                let values = wire
                    .data
                    .as_ref()
                    .and_then(Value::as_array)
                    .ok_or(JournalError::Invalid)?;
                if values.len() > crate::kernel_checkpoint::MAX_HISTORY_TURNS {
                    return Err(JournalError::TooLarge);
                }
                let decoded = values
                    .iter()
                    .map(super::images::unwrap)
                    .collect::<Result<Vec<_>, _>>()?;
                let (values, retained) = decoded.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
                wire.data = Some(Value::Array(values));
                images = Some(retained);
            }
            _ => {}
        }
    }
    let data = || wire.data.as_ref().ok_or(JournalError::Invalid);
    let event = match wire.kind.as_str() {
        "subscription_changed" => JournalEvent::SubscriptionChanged(
            serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "external_dispatch" => JournalEvent::ExternalDispatchChanged(
            serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "external_registered" => JournalEvent::ExternalOperationRegistered(
            serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "external_accepted" => JournalEvent::ExternalResultAccepted(
            serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "external_applied" => JournalEvent::ExternalResultApplied(
            serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "reply_usage" => {
            JournalEvent::ReplyUsage(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "turn_committed" => {
            JournalEvent::TurnCommitted(parse_durable_turn(data()?).map_err(|_| JournalError::Invalid)?)
        }
        "turn_progress" => JournalEvent::TurnProgress(Box::new(JournalProgress {
            checkpoint: parse_recovery_checkpoint(data()?).map_err(|_| JournalError::Invalid)?,
            placed: wire.inputs.clone(),
            model: wire.model.clone(),
            turn_id: wire.turn_id.clone(),
        })),
        "tool_rerun" => {
            JournalEvent::ToolRerun(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "tool_intent" => JournalEvent::ToolIntent(parse_calls(data()?)?),
        "history_replaced" if wire.v == EXTERNAL_VERSION => {
            JournalEvent::ContextCompacted(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "history_replaced" => JournalEvent::HistoryReplaced(parse_history(data()?)?),
        "input_accepted" => {
            JournalEvent::InputAccepted(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "input_withdrawn" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Withdrawal {
                id: JournalInputId,
            }
            let withdrawal: Withdrawal = serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?;
            JournalEvent::InputWithdrawn(withdrawal.id)
        }
        "turn_progress_cleared" if wire.data.is_none() => JournalEvent::TurnProgressCleared,
        "turn_yielded" if wire.data.is_none() => JournalEvent::TurnYielded,
        "tool_result" => JournalEvent::ToolResult(
            serde_json::from_value::<JournalToolResult>(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "script_started" => {
            JournalEvent::ScriptStarted(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "script_answered" => {
            JournalEvent::ScriptAnswered(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "script_change_started" => JournalEvent::ScriptChangeStarted(
            serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?,
        ),
        "script_change_ended" => {
            JournalEvent::ScriptChangeEnded(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        "script_diverged" => {
            JournalEvent::ScriptDiverged(serde_json::from_value(data()?.clone()).map_err(|_| JournalError::Invalid)?)
        }
        _ => return Err(JournalError::Invalid),
    };
    if form != ScriptChangeForm::of(&event) {
        return Err(JournalError::Invalid);
    }
    if (wire.v == SUBSCRIPTION_VERSION) != requires_subscription_version(&event) {
        return Err(JournalError::Invalid);
    }
    if let Some(images) = &images {
        match &event {
            JournalEvent::TurnProgress(progress) => {
                super::images::validate(Some(&progress.checkpoint.execution), &images[0])?
            }
            JournalEvent::TurnCommitted(turn) => super::images::validate(turn.execution(), &images[0])?,
            JournalEvent::HistoryReplaced(history) => {
                for (turn, retained) in history.iter().zip(images) {
                    super::images::validate(turn.execution(), retained)?;
                }
            }
            _ => return Err(JournalError::Invalid),
        }
    }
    Ok((wire.seq, wire.turn, event, images))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotWire {
    format: String,
    v: u64,
    seq: JournalSequence,
    turn: NonZeroU64,
    history: Vec<Value>,
    #[serde(default, skip_serializing_if = "is_zero")]
    context_start: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    projections: Vec<super::history::HistoryProjection>,
    open: Option<OpenWire>,
    inputs: Vec<AcceptedInput>,
    last_turn_id: Option<JournalTurnId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reply_usage: Vec<trogonai_harness_session::reply_usage::ReplyUsage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    external: Vec<ExternalOperation>,
    #[serde(
        default,
        skip_serializing_if = "crate::external_subscription::SubscriptionBook::is_empty"
    )]
    subscriptions: crate::external_subscription::SubscriptionBook,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenWire {
    checkpoint: Value,
    placed: Vec<JournalInputId>,
    model: Option<ModelId>,
    turn_id: Option<JournalTurnId>,
    intents: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    results: Vec<JournalToolResult>,
    /// Code-mode runs still open under calls without a result. Absent when
    /// there are none, so a snapshot without one reads as it always did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scripts: Vec<super::ScriptRecord>,
    /// When the code-mode runs started whose calls were answered as
    /// interrupted, and what they changed. Absent when there are none, like
    /// `scripts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    interrupted_scripts: Vec<super::ScriptRecord>,
    yielded: bool,
}

pub(super) fn encode_snapshot(state: &JournalState) -> Result<Vec<u8>, JournalError> {
    validate_state(state)?;
    let canonical = state.canonical_image_state();
    let wire = snapshot_wire_from(&canonical, 0)?;
    let bytes = bounded_json(&wire)?;
    // A snapshot records images by name, so it reads back as the canonical state.
    if decode_snapshot(&bytes)? != canonical {
        return Err(JournalError::Invalid);
    }
    Ok(bytes)
}

/// The snapshot wire of an already canonical state, with history values only
/// for turns at `from` and later.
fn snapshot_wire_from(state: &JournalState, from: usize) -> Result<SnapshotWire, JournalError> {
    let open = state
        .open
        .as_ref()
        .map(|open| {
            Ok::<_, JournalError>(OpenWire {
                checkpoint: super::images::wrap(recovery_checkpoint_json(&open.progress.checkpoint), &open.images),
                placed: open.progress.placed.clone(),
                model: open.progress.model.clone(),
                turn_id: open.progress.turn_id.clone(),
                intents: calls_json(&open.intents)?,
                results: open.results.iter().map(JournalToolResult::named).collect(),
                scripts: open.scripts.clone(),
                interrupted_scripts: open.interrupted_scripts.clone(),
                yielded: open.yielded,
            })
        })
        .transpose()?;
    let form = state
        .open
        .as_ref()
        .and_then(OpenTurn::script_changes)
        .map_or(WRITER_EPOCH_OFFSET, ScriptChangeForm::offset);
    let wire = SnapshotWire {
        format: "trogonai-session-journal".to_owned(),
        v: form
            + if (!state.projections.is_empty() || state.context_start != 0)
                && (requires_subscription_snapshot(state) || !state.external.is_empty())
            {
                PROJECTION_COMBINED_VERSION
            } else if requires_subscription_snapshot(state) {
                SUBSCRIPTION_VERSION
            } else if !state.external.is_empty() || !state.projections.is_empty() || state.context_start != 0 {
                EXTERNAL_VERSION
            } else if !state.reply_usage.is_empty() {
                USAGE_VERSION
            } else if open.as_ref().is_some_and(|open| !open.results.is_empty())
                || state.open.as_ref().is_some_and(|open| !open.images.is_empty())
                || !state.history_images.is_empty()
            {
                RESULT_VERSION
            } else {
                PLAIN_VERSION
            },
        seq: state.sequence,
        turn: state.turn,
        history: state
            .history
            .iter()
            .enumerate()
            .skip(from)
            .map(|(index, turn)| {
                let images = state
                    .history_images
                    .iter()
                    .find(|entry| entry.turn == index)
                    .map_or(&[][..], |entry| entry.results.as_slice());
                super::images::wrap(durable_turn_json(turn), images)
            })
            .collect(),
        context_start: state.context_start,
        projections: state.projections.clone(),
        open,
        inputs: state.inputs.clone(),
        last_turn_id: state.last_turn_id.clone(),
        reply_usage: state.reply_usage.receipts().to_vec(),
        external: state.external.clone(),
        subscriptions: state.subscriptions.clone(),
    };
    Ok(wire)
}

pub(super) fn decode_snapshot(bytes: &[u8]) -> Result<JournalState, JournalError> {
    check_size(bytes)?;
    decode_wire(strict_decode(bytes)?)
}

/// Decodes a snapshot wire whose size and strictness were checked by its
/// caller: by the document bound inline, or per manifest and blob by reference.
fn decode_wire(mut wire: SnapshotWire) -> Result<JournalState, JournalError> {
    let has_image_values = wire.v > WRITER_EPOCH_OFFSET;
    let records_script_changes = script_change_semantic(wire.v);
    wire.v = match records_script_changes {
        Some((_, semantic)) => semantic,
        None => semantic_version(wire.v, PROJECTION_COMBINED_VERSION)?,
    };
    if wire.format != "trogonai-session-journal" {
        return Err(JournalError::UnsupportedVersion);
    }
    if wire.history.len() > crate::kernel_checkpoint::MAX_HISTORY_TURNS {
        return Err(JournalError::TooLarge);
    }
    let mut open_images = Vec::new();
    let mut history_images = Vec::new();
    if has_image_values {
        if let Some(open) = &mut wire.open {
            let (value, images) = super::images::unwrap(&open.checkpoint)?;
            open.checkpoint = value;
            open_images = images;
        }
        for (turn, value) in wire.history.iter_mut().enumerate() {
            let (body, results) = super::images::unwrap(value)?;
            *value = body;
            if !results.is_empty() {
                history_images.push(super::images::HistoryImages { turn, results });
            }
        }
    }
    let has_results = wire.open.as_ref().is_some_and(|open| !open.results.is_empty())
        || !open_images.is_empty()
        || !history_images.is_empty();
    let projections = !wire.projections.is_empty();
    let external = !wire.external.is_empty();
    let subscriptions = !wire.subscriptions.is_empty();
    let projection_only = projections && !external && !subscriptions;
    let external_only = external && !projections && wire.context_start == 0 && !subscriptions;
    if ((wire.context_start != 0 || wire.v == PROJECTION_COMBINED_VERSION) && !projections)
        || (wire.v == EXTERNAL_VERSION && !(projection_only || external_only))
        || (wire.v < EXTERNAL_VERSION && (projections || external || subscriptions || wire.context_start != 0))
        || (wire.v == SUBSCRIPTION_VERSION && (projections || wire.context_start != 0))
        || (wire.v < SUBSCRIPTION_VERSION && subscriptions)
        || (wire.v < EXTERNAL_VERSION && (wire.v == USAGE_VERSION) == wire.reply_usage.is_empty())
        || (wire.v < USAGE_VERSION && (wire.v == RESULT_VERSION) != has_results)
    {
        return Err(JournalError::Invalid);
    }
    let open = wire
        .open
        .map(|open| {
            Ok::<_, JournalError>(OpenTurn {
                progress: JournalProgress {
                    checkpoint: parse_recovery_checkpoint(&open.checkpoint).map_err(|_| JournalError::Invalid)?,
                    placed: open.placed,
                    model: open.model,
                    turn_id: open.turn_id,
                },
                intents: parse_calls(&open.intents)?,
                results: open.results,
                images: open_images,
                scripts: open.scripts,
                interrupted_scripts: open.interrupted_scripts,
                yielded: open.yielded,
            })
        })
        .transpose()?;
    let mut reply_usage = trogonai_harness_session::reply_usage::ReplyUsageState::default();
    for reply in wire.reply_usage {
        reply_usage.record(reply).map_err(|_| JournalError::Invalid)?;
    }
    let state = JournalState {
        sequence: wire.seq,
        turn: wire.turn,
        history: parse_history(&Value::Array(wire.history))?,
        history_images,
        context_start: wire.context_start,
        projections: wire.projections,
        reply_usage,
        open,
        inputs: wire.inputs,
        last_turn_id: wire.last_turn_id,
        external: wire.external,
        subscriptions: wire.subscriptions,
        history_rewrites: Default::default(),
    };
    if records_script_changes.map(|(form, _)| form) != state.open.as_ref().and_then(OpenTurn::script_changes) {
        return Err(JournalError::Invalid);
    }
    let subscription = requires_subscription_snapshot(&state);
    if wire.v == SUBSCRIPTION_VERSION && !subscription
        || wire.v == PROJECTION_COMBINED_VERSION && !subscription && state.external.is_empty()
        || wire.v < SUBSCRIPTION_VERSION && subscription
        || wire.v == EXTERNAL_VERSION && subscription
    {
        return Err(JournalError::Invalid);
    }
    validate_state(&state)?;
    Ok(state)
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

pub(super) fn validate_state(state: &JournalState) -> Result<(), JournalError> {
    state.validate_images()?;
    state.validate_external()?;
    state.validate_projections()?;
    state
        .subscriptions
        .validate(state.sequence)
        .map_err(|error| match error {
            crate::external_subscription::SubscriptionError::Capacity => JournalError::TooLarge,
            _ => JournalError::Invalid,
        })?;
    if state
        .external
        .iter()
        .filter_map(|operation| operation.accepted_result())
        .any(|accepted| accepted.receipt.sequence > state.sequence)
    {
        return Err(JournalError::Order);
    }
    if state.inputs.len() > MAX_INPUTS || state.history.len() > crate::kernel_checkpoint::MAX_HISTORY_TURNS {
        return Err(JournalError::TooLarge);
    }
    if state.turn.get() > state.sequence.get().saturating_add(1)
        || (state.sequence.get() == 0 && *state != JournalState::default())
    {
        return Err(JournalError::Order);
    }
    let mut ids = HashSet::new();
    for input in &state.inputs {
        if !ids.insert(&input.input.id)
            || input.input.text.is_empty()
            || input.input.text.len() > 64 * 1024
            || input.turn > state.turn
        {
            return Err(JournalError::Invalid);
        }
        if input.input.kind == InputKind::Steer
            && input.disposition == InputDisposition::Pending
            && (state.open.is_none() || input.turn != state.turn)
        {
            return Err(JournalError::Invalid);
        }
    }
    if let Some(open) = &state.open {
        if open.progress.checkpoint.turn_id != state.turn
            || open
                .progress
                .model
                .as_ref()
                .is_some_and(|model| *model != open.progress.checkpoint.authority.model)
        {
            return Err(JournalError::Invalid);
        }
        validate_checkpoint(&open.progress.checkpoint)?;
        let mut ids = HashSet::new();
        for id in &open.progress.placed {
            if !ids.insert(id)
                || !state
                    .inputs
                    .iter()
                    .any(|input| input.input.id == *id && input.disposition == InputDisposition::Placed)
            {
                return Err(JournalError::Invalid);
            }
        }
        let mut starts = HashSet::new();
        if !open.interrupted_scripts.iter().all(|record| {
            record.answers.is_empty()
                && starts.insert(&record.start.call)
                && interrupted(&open.progress.checkpoint, &record.start.call)
        }) {
            return Err(JournalError::Invalid);
        }
        let mut validation = state.clone();
        let Some(reset) = validation.open.as_mut() else {
            return Err(JournalError::Invalid);
        };
        reset.intents.clear();
        reset.results.clear();
        reset.scripts.clear();
        reset.yielded = false;
        if !open.intents.is_empty() {
            validation.apply(&JournalEvent::ToolIntent(open.intents.clone()))?;
        }
        for result in &open.results {
            validation.apply(&JournalEvent::ToolResult(result.clone()))?;
        }
        for record in &open.scripts {
            for event in record.events() {
                validation.apply(&event)?;
            }
        }
        if validation.open
            != Some(OpenTurn {
                yielded: false,
                ..open.clone()
            })
        {
            return Err(JournalError::Invalid);
        }
    }
    Ok(())
}

/// The `input_withdrawn` event payload.
#[derive(Serialize)]
struct WithdrawnPayload<'a> {
    id: &'a JournalInputId,
}

/// One durable tool call as written in a journal record.
#[derive(Serialize)]
struct CallPayload<'a> {
    id: &'a ToolCallId,
    name: &'a ToolName,
    arguments_json: &'a str,
    provider_result: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issued_as: Option<&'a IssuedCallId>,
}

fn calls_json(calls: &[ToolCall]) -> Result<Value, JournalError> {
    calls
        .iter()
        .map(|call| {
            if call.provisional_id.is_some() {
                return Err(JournalError::Invalid);
            }
            let provider_result = match &call.provenance {
                Provenance::Local => None,
                Provenance::ProviderExecuted { result } => Some(result),
            };
            serde_json::to_value(CallPayload {
                id: &call.id,
                name: &call.name,
                arguments_json: &call.arguments_json,
                provider_result,
                issued_as: call.issued_as.as_ref(),
            })
            .map_err(|_| JournalError::Invalid)
        })
        .collect()
}

fn parse_calls(value: &Value) -> Result<Vec<ToolCall>, JournalError> {
    let values = value.as_array().ok_or(JournalError::Invalid)?;
    if values.len() > 128 {
        return Err(JournalError::TooLarge);
    }
    values
        .iter()
        .map(|value| {
            let call = parse_durable_tool_call(value).map_err(|_| JournalError::Invalid)?;
            if value["arguments_json"].as_str() != Some(&call.arguments_json) {
                return Err(JournalError::Invalid);
            }
            Ok(call)
        })
        .collect()
}

fn parse_history(value: &Value) -> Result<Vec<trogonai_harness_types::history::HistoryTurn>, JournalError> {
    let values = value.as_array().ok_or(JournalError::Invalid)?;
    if values.len() > crate::kernel_checkpoint::MAX_HISTORY_TURNS {
        return Err(JournalError::TooLarge);
    }
    values
        .iter()
        .map(|value| parse_durable_turn(value).map_err(|_| JournalError::Invalid))
        .collect()
}

fn bounded_json(value: &impl Serialize) -> Result<Vec<u8>, JournalError> {
    let bytes = serde_json::to_vec(value).map_err(|_| JournalError::Invalid)?;
    check_size(&bytes)?;
    Ok(bytes)
}

fn check_size(bytes: &[u8]) -> Result<(), JournalError> {
    if bytes.len() > MAX_EVENT_BYTES {
        return Err(JournalError::TooLarge);
    }
    Ok(())
}

fn strict_decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, JournalError> {
    let text = std::str::from_utf8(bytes).map_err(|_| JournalError::Invalid)?;
    if !trogonai_harness_types::json::is_strict_document(text) {
        return Err(JournalError::Invalid);
    }
    serde_json::from_slice(bytes).map_err(|_| JournalError::Invalid)
}

fn external_turn(turn: &HistoryTurn) -> bool {
    match turn {
        HistoryTurn::Assistant(turn) => !turn.execution.external_observations.is_empty(),
        HistoryTurn::Interrupted(turn) => !turn.execution.external_observations.is_empty(),
        HistoryTurn::CompactedSummary(_) => false,
    }
}

fn requires_subscription_version(event: &JournalEvent) -> bool {
    match event {
        JournalEvent::SubscriptionChanged(_) => true,
        JournalEvent::TurnProgress(progress) => !progress.checkpoint.execution.external_observations.is_empty(),
        JournalEvent::TurnCommitted(turn) => external_turn(turn),
        JournalEvent::HistoryReplaced(history) => history.iter().any(external_turn),
        _ => false,
    }
}

fn requires_subscription_snapshot(state: &JournalState) -> bool {
    !state.subscriptions.is_empty()
        || state.history.iter().any(external_turn)
        || state
            .open
            .as_ref()
            .is_some_and(|open| !open.progress.checkpoint.execution.external_observations.is_empty())
}

/// A turn's blob: the digest that names it and its bytes.
pub(super) type TurnBlob = (ContentHash, Vec<u8>);

/// A record split into a bounded part and the turn blobs it adds.
pub(super) struct ReferenceRecord {
    pub(super) bytes: Vec<u8>,
    /// The turns it names that a reader cannot take from a known prefix, in order.
    pub(super) blobs: Vec<TurnBlob>,
}

impl ReferenceRecord {
    /// The record's blobs by digest, as a reader of the record would find them.
    fn lookup(&self) -> HashMap<ContentHash, &[u8]> {
        self.blobs
            .iter()
            .map(|(digest, bytes)| (*digest, bytes.as_slice()))
            .collect()
    }
}

/// Moves turn values into blobs, returning the references that replace them.
fn to_blobs(turns: &[Value]) -> Result<(Vec<Value>, Vec<TurnBlob>), JournalError> {
    let mut refs = Vec::with_capacity(turns.len());
    let mut blobs = Vec::with_capacity(turns.len());
    for turn in turns {
        let bytes = bounded_json(turn)?;
        let digest = ContentHash::of(&bytes);
        refs.push(blob_entry(&digest));
        blobs.push((digest, bytes));
    }
    Ok((refs, blobs))
}

/// The turn values named by `digests`. A blob that is missing or whose bytes do
/// not hash to its name is invalid: a turn is never guessed.
fn resolve<'a>(
    digests: &[ContentHash],
    blob: impl Fn(&ContentHash) -> Option<&'a [u8]>,
) -> Result<Vec<Value>, JournalError> {
    digests
        .iter()
        .map(|digest| {
            let bytes = blob(digest).ok_or(JournalError::Invalid)?;
            if ContentHash::of(bytes) != *digest {
                return Err(JournalError::Invalid);
            }
            strict_decode::<Value>(bytes)
        })
        .collect()
}

/// Encodes by reference, reusing `known` digests for the history prefix they
/// cover instead of serializing and hashing those turns again. Committed turns
/// do not change, so a checkpoint costs the turns added since the last one.
/// With an empty prefix the whole snapshot is proven by a round trip; with a
/// known prefix only the new turns are, since proving the rest again would cost
/// what the prefix exists to save.
pub(super) fn encode_snapshot_by_reference(
    state: &JournalState,
    known: &[ContentHash],
) -> Result<ReferenceRecord, JournalError> {
    if known.len() > state.history.len() {
        return Err(JournalError::Invalid);
    }
    validate_state(state)?;
    let canonical = state.canonical_image_state();
    let mut wire = snapshot_wire_from(&canonical, known.len())?;
    let history = std::mem::take(&mut wire.history);
    if !known.is_empty() {
        // Each new turn must read back as its canonical form: images named, not inline.
        for (turn, expected) in history.iter().zip(&canonical.history[known.len()..]) {
            let (body, _) = super::images::unwrap(turn)?;
            if parse_durable_turn(&body).map_err(|_| JournalError::Invalid)? != *expected {
                return Err(JournalError::Invalid);
            }
        }
    }
    let (refs, blobs) = to_blobs(&history)?;
    wire.history = known.iter().map(blob_entry).chain(refs).collect();
    wire.v = to_reference(wire.v)?;
    let record = ReferenceRecord {
        bytes: bounded_json(&wire)?,
        blobs,
    };
    if known.is_empty() {
        // The same round trip the inline encoder proves, without the store.
        let lookup = record.lookup();
        let ParsedSnapshot::Reference(parsed) = parse_snapshot(&record.bytes)? else {
            return Err(JournalError::Invalid);
        };
        if parsed.decode(|digest| lookup.get(digest).copied())? != canonical {
            return Err(JournalError::Invalid);
        }
    }
    Ok(record)
}

/// A snapshot parsed once: decoded when inline, or waiting for its blobs.
pub(super) enum ParsedSnapshot {
    Inline(Box<JournalState>),
    Reference(ReferenceManifest),
}

pub(super) fn parse_snapshot(bytes: &[u8]) -> Result<ParsedSnapshot, JournalError> {
    check_size(bytes)?;
    let mut wire: SnapshotWire = strict_decode(bytes)?;
    let Some(inline) = inline_of_reference(wire.v) else {
        return decode_wire(wire).map(|state| ParsedSnapshot::Inline(Box::new(state)));
    };
    let digests = digests_of(&wire.history)?;
    wire.v = inline;
    Ok(ParsedSnapshot::Reference(ReferenceManifest {
        wire: Box::new(wire),
        digests,
    }))
}

/// A by-reference snapshot: the blobs it names, then the state they complete.
pub(super) struct ReferenceManifest {
    wire: Box<SnapshotWire>,
    digests: Vec<ContentHash>,
}

impl ReferenceManifest {
    /// The turn blobs this manifest names, in history order.
    pub(super) fn digests(&self) -> &[ContentHash] {
        &self.digests
    }

    pub(super) fn decode<'a>(
        self,
        blob: impl Fn(&ContentHash) -> Option<&'a [u8]>,
    ) -> Result<JournalState, JournalError> {
        let mut wire = *self.wire;
        wire.history = resolve(&self.digests, blob)?;
        decode_wire(wire)
    }
}

fn blob_entry(digest: &ContentHash) -> Value {
    Value::Object(serde_json::Map::from_iter([(
        "blob".to_owned(),
        Value::String(digest.to_string()),
    )]))
}

fn digests_of(entries: &[Value]) -> Result<Vec<ContentHash>, JournalError> {
    entries.iter().map(blob_ref).collect()
}

fn blob_ref(entry: &Value) -> Result<ContentHash, JournalError> {
    let Some(Value::String(hex)) = entry
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("blob"))
    else {
        return Err(JournalError::Invalid);
    };
    ContentHash::parse(hex).ok_or(JournalError::Invalid)
}

#[cfg(test)]
#[path = "codec_compatibility_tests.rs"]
mod compatibility_tests;
