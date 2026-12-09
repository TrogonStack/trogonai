//! What a child produced, and what it costs to keep.

use std::num::NonZeroU32;

use trogonai_harness_types::{SessionId, UnixMillis};

use crate::lifecycle::State;
use crate::name::{OperationId, SubagentName};

use super::MAX_DELIVERY_PAGE;
use super::ledger::MutationError;
use super::text::{ActivityToolName, DeliveryContent};

/// What kind of thing a child said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeliveryKind {
    /// The child talking.
    Message,
    /// The child reaching a point in the work it was told to report.
    Milestone,
    /// The child stopping.
    Terminal,
    /// The clock, on a child that was asked to report as it went.
    Interval,
    /// The child asking somebody to allow something.
    Approval,
    /// The child using a tool.
    ToolActivity,
}

impl DeliveryKind {
    /// The spelling this kind is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Milestone => "milestone",
            Self::Terminal => "terminal",
            Self::Interval => "interval",
            Self::Approval => "approval",
            Self::ToolActivity => "tool_activity",
        }
    }
}

/// Where a tool call had got to when the child reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolActivityPhase {
    /// The call went out.
    Started,
    /// The call came back with an answer.
    Succeeded,
    /// The call came back with a problem.
    Failed,
    /// The call was not allowed to happen.
    Denied,
}

impl ToolActivityPhase {
    /// The spelling this phase is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Denied => "denied",
        }
    }
}

/// A child using a tool.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ToolActivity {
    /// What the child called the tool.
    pub tool_name: ActivityToolName,
    /// Where the call had got to.
    pub phase: ToolActivityPhase,
}

/// A state a child can stop in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalState {
    /// It finished the work.
    Completed,
    /// Something went wrong.
    Failed,
    /// Somebody stopped it.
    Cancelled,
}

impl TerminalState {
    /// The stopping state this is, if it is one.
    #[must_use]
    pub const fn of(state: State) -> Option<Self> {
        match state {
            State::Completed => Some(Self::Completed),
            State::Failed => Some(Self::Failed),
            State::Cancelled => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// The state this stands for.
    #[must_use]
    pub const fn state(self) -> State {
        match self {
            Self::Completed => State::Completed,
            Self::Failed => State::Failed,
            Self::Cancelled => State::Cancelled,
        }
    }

    /// The spelling this state is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.state().label()
    }
}

/// What a delivery carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryPayload {
    /// What the child said.
    Message(DeliveryContent),
    /// The milestone it reached.
    Milestone(SubagentName),
    /// The state it stopped in.
    Terminal(TerminalState),
    /// Where it had got to when the clock came round, and how many ticks of the
    /// clock this one report stands for.
    Interval {
        /// What the child was doing.
        state: State,
        /// How many reports were folded into this one.
        coalesced_ticks: NonZeroU32,
    },
    /// What it is asking somebody to allow.
    Approval(DeliveryContent),
    /// The tool it used.
    ToolActivity(ToolActivity),
}

impl DeliveryPayload {
    /// What kind of thing this is.
    #[must_use]
    pub const fn kind(&self) -> DeliveryKind {
        match self {
            Self::Message(_) => DeliveryKind::Message,
            Self::Milestone(_) => DeliveryKind::Milestone,
            Self::Terminal(_) => DeliveryKind::Terminal,
            Self::Interval { .. } => DeliveryKind::Interval,
            Self::Approval(_) => DeliveryKind::Approval,
            Self::ToolActivity(_) => DeliveryKind::ToolActivity,
        }
    }
}

/// Something a child produced, before the record has given it a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryInput {
    /// What this delivery is called.
    pub id: OperationId,
    /// The session that produced it.
    pub source_id: SessionId,
    /// The session it is for.
    pub target_id: SessionId,
    /// The unit of work it belongs to, when it belongs to one.
    pub work_id: Option<OperationId>,
    /// The operation that caused it, when one did.
    pub operation_id: Option<OperationId>,
    /// Whether the manager has already admitted that operation's identity.
    ///
    /// Only meaningful for an operation id issued under manager authority: an
    /// identity nobody admitted is a replay, and the record refuses it.
    pub operation_identity_admitted: bool,
    /// When it happened.
    pub timestamp_ms: UnixMillis,
    /// What it carries.
    pub payload: DeliveryPayload,
}

/// Something a child produced, in the place the record gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// Where this sits in the order the child produced things.
    pub sequence: u64,
    /// Which revision of the record introduced it.
    pub revision: u64,
    /// What this delivery is called.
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
    /// What it carries.
    pub payload: DeliveryPayload,
}

impl Delivery {
    /// The delivery this input becomes once the record has placed it.
    #[must_use]
    pub fn from_input(sequence: u64, revision: u64, input: DeliveryInput) -> Self {
        Self {
            sequence,
            revision,
            id: input.id,
            source_id: input.source_id,
            target_id: input.target_id,
            work_id: input.work_id,
            operation_id: input.operation_id,
            timestamp_ms: input.timestamp_ms,
            payload: input.payload,
        }
    }

    /// Whether this delivery is the one that input would have produced.
    ///
    /// Asked when an input arrives under an id the record already holds: the
    /// same thing said twice is a retry, and anything else under that id is a
    /// mistake. The timestamp is deliberately not compared, because a retry
    /// carries whatever clock the retry was sent under.
    #[must_use]
    pub fn matches_input(&self, input: &DeliveryInput) -> bool {
        self.source_id == input.source_id
            && self.target_id == input.target_id
            && self.work_id == input.work_id
            && self.operation_id == input.operation_id
            && self.payload == input.payload
    }
}

/// What appending a delivery did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppendResult {
    /// It went in, at this sequence.
    Appended(u64),
    /// It was already there, at this sequence.
    Duplicate(u64),
}

impl AppendResult {
    /// The sequence the delivery sits at, however it got there.
    #[must_use]
    pub const fn sequence(self) -> u64 {
        match self {
            Self::Appended(sequence) | Self::Duplicate(sequence) => sequence,
        }
    }
}

/// A run of deliveries handed to a reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Which revision of the record this page was read from.
    pub generation: u64,
    /// The deliveries.
    pub deliveries: Vec<Delivery>,
    /// The last sequence this page covers.
    pub through_sequence: u64,
    /// Whether there is more after it.
    pub has_more: bool,
    /// How far eviction has run under this reader, when the reader has not yet
    /// acknowledged that it lost something.
    pub retention_gap_through: Option<u64>,
}

/// How many deliveries one page may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageLimit(usize);

impl PageLimit {
    /// The most a page may ever carry.
    pub const MAX: usize = MAX_DELIVERY_PAGE;

    /// A page of one delivery.
    pub const ONE: Self = Self(1);

    /// Reads a limit somebody asked for.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidCursor`] when it is nothing or more than
    /// [`Self::MAX`].
    pub const fn new(limit: usize) -> Result<Self, MutationError> {
        if limit == 0 || limit > Self::MAX {
            return Err(MutationError::InvalidCursor);
        }
        Ok(Self(limit))
    }

    /// How many that is.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}
