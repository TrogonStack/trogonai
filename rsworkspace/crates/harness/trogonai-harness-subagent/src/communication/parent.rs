//! What a parent turn is shown of its children, and how much of it fits.
//!
//! A parent reads its children through a model turn rather than through a
//! screen, so what it sees has to fit in one bounded block of trusted context. A
//! long message therefore arrives as a run of parts, each ending on a character
//! boundary and each carrying where in the whole message it sits, so the parent
//! can be handed the rest at the next turn without ever being handed a fragment
//! it could mistake for the whole.

use std::num::NonZeroU32;

use trogonai_harness_types::{SessionId, UnixMillis};

use crate::lifecycle::State;
use crate::name::{OperationId, SubagentName};

use super::MAX_TRUSTED_CONTEXT_BYTES;
use super::canonical::{PartView, PayloadView, parent_part_json};
use super::delivery::{Delivery, DeliveryPayload, TerminalState, ToolActivity};
use super::ledger::MutationError;
use super::text::DeliveryContent;

mod constants;

use constants::{CONTEXT_CLOSE, CONTEXT_OPEN, LINE_PREFIX, PARENT_RETENTION_GAP_ID};

/// One part of a message, as the parent is shown it.
///
/// Dropped here, because a field that is always another field is a way of disagreeing with it:
/// the part's id is the logical message id, and is written out under that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentMessagePart {
    /// Where this part begins in the whole message.
    pub offset: u64,
    /// Where it ends.
    pub end_offset: u64,
    /// How long the whole message is.
    pub total_bytes: u64,
    /// Whether there is more of the message after this part.
    pub more: bool,
    /// The part itself.
    pub content: DeliveryContent,
}

/// An approval, as much of it as the parent is shown.
///
/// The label is plain text rather than an [`super::text::ApprovalProjection`]
/// because it is a prefix of one: a label too long to fit is cut back until it
/// does, and what is left can be empty, which an approval's own label may never
/// be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentApprovalPart {
    /// As much of the one line a person is shown as fits.
    pub label: String,
    /// Whether the rest of it was left out.
    pub truncated: bool,
    /// How long the whole label is.
    pub total_bytes: u64,
}

/// What kind of thing the parent is being shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParentDeliveryKind {
    /// Part of the child talking.
    Message,
    /// A point in the work the child was told to report.
    Milestone,
    /// The child stopping.
    Terminal,
    /// The clock.
    Interval,
    /// The child asking somebody to allow something.
    Approval,
    /// The child using a tool.
    ToolActivity,
    /// A run of deliveries the record threw away before the parent read them.
    RetentionGap,
}

impl ParentDeliveryKind {
    /// The spelling this kind is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Milestone => "milestone",
            Self::Terminal => "terminal",
            Self::Interval => "interval",
            Self::Approval => "approval",
            Self::ToolActivity => "tool_activity",
            Self::RetentionGap => "retention_gap",
        }
    }
}

/// What one projection unit carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParentDeliveryPayload {
    /// Part of what the child said.
    Message(ParentMessagePart),
    /// The milestone it reached.
    Milestone(SubagentName),
    /// The state it stopped in.
    Terminal(TerminalState),
    /// Where it had got to when the clock came round.
    Interval {
        /// What the child was doing.
        state: State,
        /// How many reports were folded into this one.
        coalesced_ticks: NonZeroU32,
    },
    /// What it is asking somebody to allow.
    Approval(ParentApprovalPart),
    /// The tool it used.
    ToolActivity(ToolActivity),
    /// How far eviction ran before the parent got here.
    RetentionGap {
        /// The last sequence that was thrown away.
        evicted_through: u64,
    },
}

impl ParentDeliveryPayload {
    /// What kind of thing this is.
    #[must_use]
    pub const fn kind(&self) -> ParentDeliveryKind {
        match self {
            Self::Message(_) => ParentDeliveryKind::Message,
            Self::Milestone(_) => ParentDeliveryKind::Milestone,
            Self::Terminal(_) => ParentDeliveryKind::Terminal,
            Self::Interval { .. } => ParentDeliveryKind::Interval,
            Self::Approval(_) => ParentDeliveryKind::Approval,
            Self::ToolActivity(_) => ParentDeliveryKind::ToolActivity,
            Self::RetentionGap { .. } => ParentDeliveryKind::RetentionGap,
        }
    }
}

/// One thing the parent turn is shown, at a size that fits in its context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentDeliveryPart {
    /// The sequence of the delivery this came from.
    pub sequence: u64,
    /// The revision of the record that delivery was written at.
    pub revision: u64,
    /// The name of that delivery, which every part of it shares.
    pub id: OperationId,
    /// The session that produced it.
    pub source_id: SessionId,
    /// The session it is for.
    pub target_id: SessionId,
    /// The unit of work it belongs to, when it belongs to one.
    pub work_id: Option<OperationId>,
    /// The operation that caused it, when one did.
    pub operation_id: Option<OperationId>,
    /// When it happened.
    pub timestamp_ms: UnixMillis,
    /// What the parent is shown.
    pub payload: ParentDeliveryPayload,
}

impl ParentDeliveryPart {
    /// This part as the encoder reads it.
    #[must_use]
    pub(super) fn view(&self) -> PartView<'_> {
        PartView {
            sequence: self.sequence,
            revision: self.revision,
            id: self.id.as_str(),
            source_id: self.source_id.as_str(),
            target_id: self.target_id.as_str(),
            work_id: self.work_id.as_ref().map(OperationId::as_str),
            operation_id: self.operation_id.as_ref().map(OperationId::as_str),
            timestamp_ms: self.timestamp_ms,
            payload: match &self.payload {
                ParentDeliveryPayload::Message(part) => PayloadView::Message {
                    offset: part.offset,
                    end_offset: part.end_offset,
                    total_bytes: part.total_bytes,
                    more: part.more,
                    content: part.content.as_str(),
                },
                ParentDeliveryPayload::Milestone(name) => PayloadView::Milestone(name.as_str()),
                ParentDeliveryPayload::Terminal(state) => PayloadView::Terminal(*state),
                ParentDeliveryPayload::Interval { state, coalesced_ticks } => PayloadView::Interval {
                    state: *state,
                    coalesced_ticks: *coalesced_ticks,
                },
                ParentDeliveryPayload::Approval(part) => PayloadView::Approval {
                    label: &part.label,
                    truncated: part.truncated,
                    total_bytes: part.total_bytes,
                },
                ParentDeliveryPayload::ToolActivity(activity) => PayloadView::ToolActivity {
                    tool_name: activity.tool_name.as_str(),
                    phase: activity.phase,
                },
                ParentDeliveryPayload::RetentionGap { evicted_through } => PayloadView::RetentionGap {
                    evicted_through: *evicted_through,
                },
            },
        }
    }

    /// What acknowledging this part says.
    ///
    /// Only a message part covers a stretch of something longer, so every other
    /// kind acknowledges the whole of itself and reports no offsets.
    #[must_use]
    pub fn acknowledgement(&self) -> ParentAcknowledgement {
        let message = match &self.payload {
            ParentDeliveryPayload::Message(part) => Some(part),
            _ => None,
        };
        ParentAcknowledgement {
            sequence: self.sequence,
            delivery_id: self.id.clone(),
            start_offset: message.map_or(0, |part| part.offset),
            end_offset: message.map_or(0, |part| part.end_offset),
            total_bytes: message.map_or(0, |part| part.total_bytes),
        }
    }
}

/// A run of parts handed to one parent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentPage {
    /// Which revision of the record this page was read from.
    pub generation: u64,
    /// The parts.
    pub deliveries: Vec<ParentDeliveryPart>,
    /// The last sequence this page covers.
    pub through_sequence: u64,
    /// Whether there is more after it.
    pub has_more: bool,
}

/// What a parent turn says it has taken in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentAcknowledgement {
    /// The sequence acknowledged.
    pub sequence: u64,
    /// The delivery acknowledged.
    pub delivery_id: OperationId,
    /// Where in that delivery the acknowledged part began.
    pub start_offset: u64,
    /// Where it ended.
    pub end_offset: u64,
    /// How long the whole thing is.
    pub total_bytes: u64,
}

impl ParentAcknowledgement {
    /// Whether this acknowledges what the parent will never be shown, rather
    /// than anything the child said.
    #[must_use]
    pub fn names_retention_gap(&self) -> bool {
        self.delivery_id.as_str() == PARENT_RETENTION_GAP_ID
    }
}

/// Where the parent's own turn has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ParentDeliveryState {
    /// Not in a turn.
    #[default]
    Idle,
    /// In the middle of one.
    Running,
    /// Between turns.
    TurnBoundary,
}

impl ParentDeliveryState {
    /// Whether a child's deliveries may go in now.
    ///
    /// Only between turns: putting them in anywhere else would either interrupt
    /// a turn already under way or arrive before there is a turn to hold them.
    #[must_use]
    pub const fn decide(self) -> BoundaryDecision {
        match self {
            Self::Idle | Self::Running => BoundaryDecision::Wait,
            Self::TurnBoundary => BoundaryDecision::Inject,
        }
    }
}

/// What to do with what a child has said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundaryDecision {
    /// Hold it until the parent is between turns.
    Wait,
    /// Put it in.
    Inject,
}

/// The parts would not fit in one block of trusted context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("those deliveries would not fit in one block of trusted context")]
pub struct RenderError;

/// The block of trusted context these parts make up.
///
/// Each part is written as JSON so that whatever a child put in it stays inside
/// its own field and cannot be read as instructions to the parent.
///
/// # Errors
///
/// [`RenderError`] when the whole block would be longer than
/// [`MAX_TRUSTED_CONTEXT_BYTES`].
pub fn render_trusted_context(parts: &[ParentDeliveryPart]) -> Result<String, RenderError> {
    let mut rendered = String::from(CONTEXT_OPEN);
    for part in parts {
        rendered.push_str(LINE_PREFIX);
        rendered.push_str(&parent_part_json(&part.view()));
        rendered.push('\n');
    }
    rendered.push_str(CONTEXT_CLOSE);
    if rendered.len() > MAX_TRUSTED_CONTEXT_BYTES {
        return Err(RenderError);
    }
    Ok(rendered)
}

/// Whether one part on its own fits in a block of trusted context.
fn part_fits(view: &PartView<'_>) -> bool {
    let bytes =
        CONTEXT_OPEN.len() + LINE_PREFIX.len() + parent_part_json(view).len() + "\n".len() + CONTEXT_CLOSE.len();
    bytes <= MAX_TRUSTED_CONTEXT_BYTES
}

/// A message part of this delivery, without building one.
fn message_view<'a>(delivery: &'a Delivery, content: &'a str, start: usize, end: usize) -> PartView<'a> {
    PartView {
        sequence: delivery.sequence,
        revision: delivery.revision,
        id: delivery.id.as_str(),
        source_id: delivery.source_id.as_str(),
        target_id: delivery.target_id.as_str(),
        work_id: delivery.work_id.as_ref().map(OperationId::as_str),
        operation_id: delivery.operation_id.as_ref().map(OperationId::as_str),
        timestamp_ms: delivery.timestamp_ms,
        payload: PayloadView::Message {
            offset: start as u64,
            end_offset: end as u64,
            total_bytes: content.len() as u64,
            more: end != content.len(),
            content: &content[start..end],
        },
    }
}

/// An approval part of this delivery, without building one.
fn approval_view<'a>(delivery: &'a Delivery, label: &'a str, end: usize, truncated: bool) -> PartView<'a> {
    PartView {
        sequence: delivery.sequence,
        revision: delivery.revision,
        id: delivery.id.as_str(),
        source_id: delivery.source_id.as_str(),
        target_id: delivery.target_id.as_str(),
        work_id: delivery.work_id.as_ref().map(OperationId::as_str),
        operation_id: delivery.operation_id.as_ref().map(OperationId::as_str),
        timestamp_ms: delivery.timestamp_ms,
        payload: PayloadView::Approval {
            label: &label[..end],
            truncated,
            total_bytes: label.len() as u64,
        },
    }
}

/// How much of a message, starting here, fits in one part.
///
/// A binary search rather than a scan because how much fits depends on how the
/// content escapes, which is only known by encoding it. Every candidate is
/// pulled back to a character boundary first, so no part can end inside a
/// character.
pub(super) fn select_message_part_end(delivery: &Delivery, content: &str, start: usize) -> Option<usize> {
    if part_fits(&message_view(delivery, content, start, content.len())) {
        return Some(content.len());
    }

    let mut low = start;
    let mut high = content.len();
    while low < high {
        let mut candidate = low + (high - low).div_ceil(2);
        candidate = boundary_at_or_before(content, start, candidate);
        if candidate == low {
            candidate = next_boundary(content, low)?;
        }
        if candidate > high {
            return None;
        }
        if part_fits(&message_view(delivery, content, start, candidate)) {
            low = candidate;
        } else {
            high = boundary_before(content, candidate)?;
        }
    }
    if low > start { Some(low) } else { None }
}

/// How much of an approval's label fits in one part.
///
/// Unlike a message, a label that will not fit is shown cut short rather than
/// continued, so this ends at the last boundary that fits and says so. It gives
/// up only if even an empty truncated label would not fit.
fn select_approval_part_end(delivery: &Delivery, label: &str) -> Option<usize> {
    if part_fits(&approval_view(delivery, label, label.len(), false)) {
        return Some(label.len());
    }
    if !part_fits(&approval_view(delivery, label, 0, true)) {
        return None;
    }

    let mut low = 0;
    let Some(mut high) = boundary_before(label, label.len()) else {
        return Some(0);
    };
    while low < high {
        let mut candidate = low + (high - low).div_ceil(2);
        candidate = boundary_at_or_before(label, low, candidate);
        if candidate == low {
            let Some(next) = next_boundary(label, low) else {
                return Some(low);
            };
            candidate = next;
        }
        if candidate > high {
            return Some(low);
        }
        if part_fits(&approval_view(delivery, label, candidate, true)) {
            low = candidate;
        } else {
            let Some(prior) = boundary_before(label, candidate) else {
                return Some(low);
            };
            high = prior;
        }
    }
    Some(low)
}

/// The last character boundary at or before this offset, never before `floor`.
fn boundary_at_or_before(text: &str, floor: usize, raw_offset: usize) -> usize {
    let mut offset = raw_offset.min(text.len());
    while offset > floor && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The last character boundary strictly before this offset.
fn boundary_before(text: &str, offset: usize) -> Option<usize> {
    if offset == 0 {
        return None;
    }
    let mut prior = offset - 1;
    while prior != 0 && !text.is_char_boundary(prior) {
        prior -= 1;
    }
    Some(prior)
}

/// The first character boundary strictly after this one.
fn next_boundary(text: &str, offset: usize) -> Option<usize> {
    text.get(offset..)
        .and_then(|rest| rest.chars().next())
        .map(|character| offset + character.len_utf8())
}

/// The part of this delivery the parent is shown, starting at this offset.
///
/// # Errors
///
/// [`MutationError::InvalidCursor`] when the offset is not a character boundary
/// inside the message, and [`MutationError::InvalidDelivery`] when nothing of
/// the delivery would fit or when it is one the parent is never shown.
pub(super) fn own_parent_delivery_part(
    delivery: &Delivery,
    raw_start_offset: u64,
) -> Result<ParentDeliveryPart, MutationError> {
    let payload = match &delivery.payload {
        DeliveryPayload::Message(content) => {
            let text = content.as_str();
            let start = usize::try_from(raw_start_offset).map_err(|_| MutationError::InvalidCursor)?;
            if start >= text.len() || !text.is_char_boundary(start) {
                return Err(MutationError::InvalidCursor);
            }
            let end = select_message_part_end(delivery, text, start).ok_or(MutationError::InvalidDelivery)?;
            ParentDeliveryPayload::Message(ParentMessagePart {
                offset: raw_start_offset,
                end_offset: end as u64,
                total_bytes: text.len() as u64,
                more: end != text.len(),
                content: DeliveryContent::new(&text[start..end])
                    .expect("a stretch of bounded content is bounded content"),
            })
        }
        DeliveryPayload::Milestone(name) => ParentDeliveryPayload::Milestone(name.clone()),
        DeliveryPayload::Terminal(state) => ParentDeliveryPayload::Terminal(*state),
        DeliveryPayload::Interval { state, coalesced_ticks } => ParentDeliveryPayload::Interval {
            state: *state,
            coalesced_ticks: *coalesced_ticks,
        },
        DeliveryPayload::Approval(label) => {
            let text = label.as_str();
            let end = select_approval_part_end(delivery, text).ok_or(MutationError::InvalidDelivery)?;
            ParentDeliveryPayload::Approval(ParentApprovalPart {
                label: text[..end].to_owned(),
                truncated: end != text.len(),
                total_bytes: text.len() as u64,
            })
        }
        DeliveryPayload::ToolActivity(_) => return Err(MutationError::InvalidDelivery),
    };
    Ok(ParentDeliveryPart {
        sequence: delivery.sequence,
        revision: delivery.revision,
        id: delivery.id.clone(),
        source_id: delivery.source_id.clone(),
        target_id: delivery.target_id.clone(),
        work_id: delivery.work_id.clone(),
        operation_id: delivery.operation_id.clone(),
        timestamp_ms: delivery.timestamp_ms,
        payload,
    })
}

/// The part standing for what the parent will never be shown.
///
/// # Errors
///
/// [`MutationError::InvalidCursor`] when nothing has been evicted, which is not
/// a gap to report.
pub(super) fn own_parent_retention_gap(
    source_id: &SessionId,
    target_id: &SessionId,
    evicted_through: u64,
) -> Result<ParentDeliveryPart, MutationError> {
    if evicted_through == 0 {
        return Err(MutationError::InvalidCursor);
    }
    Ok(ParentDeliveryPart {
        sequence: evicted_through,
        revision: 0,
        id: OperationId::new(PARENT_RETENTION_GAP_ID).expect("the retention gap id is an operation id"),
        source_id: source_id.clone(),
        target_id: target_id.clone(),
        work_id: None,
        operation_id: None,
        timestamp_ms: UnixMillis::new(0),
        payload: ParentDeliveryPayload::RetentionGap { evicted_through },
    })
}
