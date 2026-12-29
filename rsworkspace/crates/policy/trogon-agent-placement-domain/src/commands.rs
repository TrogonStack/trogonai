//! The three placement commands. Place/move/remove decide against one Agent
//! placement stream with optimistic concurrency so concurrent writers cannot
//! both succeed. Same-destination moves and already-missing removals confirm
//! without appending ([`PlacementDecision::Confirm`]).

use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::hierarchy_agent_placements::v1alpha1;

use crate::ids::{PlacementStreamId, ProjectId};
use crate::state::AgentPlacementStateView;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "command snapshot policy stays next to the command declarations"
    )
)]
const SNAPSHOT_EVERY: NonZeroU64 = NonZeroU64::new(32).unwrap();
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "command snapshot policy stays next to the command declarations"
    )
)]
const CADENCE: SnapshotCadence = SnapshotCadence::EveryEvents(SNAPSHOT_EVERY);

fn placement_event(
    payload: impl Into<trogonai_proto::hierarchy_agent_placements::AgentPlacementEventCase>,
) -> v1alpha1::AgentPlacementEvent {
    v1alpha1::AgentPlacementEvent {
        event: Some(payload.into()),
    }
}

/// Adapter-facing decide outcome: confirm concurrency without append, or append.
#[derive(Debug)]
pub enum PlacementDecision<C>
where
    C: Decider<Event = v1alpha1::AgentPlacementEvent>,
{
    /// StreamUnchanged concurrency held; append no events.
    Confirm,
    /// Append the decision's events under the command write precondition.
    Append(Decision<C>),
}

impl<C> PlacementDecision<C>
where
    C: Decider<Event = v1alpha1::AgentPlacementEvent>,
{
    pub fn is_confirm(&self) -> bool {
        matches!(self, Self::Confirm)
    }
}

/// Records the first current Project affiliation for an Agent, or re-places after
/// removal. Project liveness is admission outside this decider. Genesis `parent`
/// on Agent or Project creation is never evidence for this command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceAgent {
    pub stream_id: PlacementStreamId,
    pub project_id: ProjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaceAgentError {
    #[error("agent '{agent}' is already placed; use MoveAgent")]
    AlreadyPlaced { agent: String },
    #[error("command names a different tenant or Agent from this placement history")]
    IdentityMismatch { agent: String },
}

impl PlaceAgentError {
    /// Stable reason code within [`crate::AGENT_PLACEMENT_ERROR_DOMAIN`].
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::AlreadyPlaced { .. } => "AGENT_ALREADY_PLACED",
            Self::IdentityMismatch { .. } => "AGENT_PLACEMENT_IDENTITY_MISMATCH",
        }
    }
}

impl PlaceAgent {
    pub fn new(stream_id: PlacementStreamId, project_id: ProjectId) -> Self {
        Self { stream_id, project_id }
    }

    /// Adapter entry: place always appends when accepted.
    pub fn decide_placement(
        state: &AgentPlacementStateView,
        command: &Self,
    ) -> Result<PlacementDecision<Self>, PlaceAgentError> {
        if let Some(tenant) = state.tenant()
            && tenant != *command.stream_id.tenant()
        {
            return Err(PlaceAgentError::IdentityMismatch {
                agent: command.stream_id.agent_id().to_string(),
            });
        }
        if let Some(agent) = state.agent_id()
            && agent != *command.stream_id.agent_id()
        {
            return Err(PlaceAgentError::IdentityMismatch {
                agent: command.stream_id.agent_id().to_string(),
            });
        }
        if state.is_placed() {
            return Err(PlaceAgentError::AlreadyPlaced {
                agent: command.stream_id.agent_id().to_string(),
            });
        }
        Ok(PlacementDecision::Append(Decision::event(placement_event(
            v1alpha1::AgentPlaced {
                tenant: command.stream_id.tenant().to_proto().into(),
                agent_id: command.stream_id.agent_id().to_proto().into(),
                project_id: command.project_id.to_proto().into(),
            },
        ))))
    }
}

impl Decider for PlaceAgent {
    type StreamId = PlacementStreamId;
    type State = AgentPlacementStateView;
    type Event = v1alpha1::AgentPlacementEvent;
    type DecideError = PlaceAgentError;
    /// Hosts omit expected_revision on first place; re-place after remove uses the
    /// current stream head. StreamUnchanged covers both (ADR membership pattern).
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let PlacementDecision::Append(decision) = Self::decide_placement(state, command)? else {
            return Err(PlaceAgentError::AlreadyPlaced {
                agent: command.stream_id.agent_id().to_string(),
            });
        };
        Ok(decision)
    }
}

/// Moves an already placed Agent to another Project. Same-destination moves
/// confirm without an event when the explicit source matches current placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveAgent {
    pub stream_id: PlacementStreamId,
    pub source_project_id: ProjectId,
    pub project_id: ProjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoveAgentError {
    #[error("agent '{agent}' is not placed")]
    NotPlaced { agent: String },
    #[error("explicit source Project does not match current placement")]
    SourceMismatch { agent: String },
    #[error("command names a different tenant or Agent from this placement history")]
    IdentityMismatch { agent: String },
    /// Confirm-only outcome surfaced through [`Decider::decide`]. Prefer
    /// [`MoveAgent::decide_placement`].
    #[error("agent placement already matches the requested Project")]
    Confirm { agent: String },
}

impl MoveAgentError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotPlaced { .. } => "AGENT_NOT_PLACED",
            Self::SourceMismatch { .. } => "AGENT_PLACEMENT_SOURCE_MISMATCH",
            Self::IdentityMismatch { .. } => "AGENT_PLACEMENT_IDENTITY_MISMATCH",
            Self::Confirm { .. } => "AGENT_PLACEMENT_CONFIRM",
        }
    }

    pub const fn is_confirm(&self) -> bool {
        matches!(self, Self::Confirm { .. })
    }
}

impl MoveAgent {
    pub fn new(stream_id: PlacementStreamId, source_project_id: ProjectId, project_id: ProjectId) -> Self {
        Self {
            stream_id,
            source_project_id,
            project_id,
        }
    }

    /// Adapter entry: `Confirm` when source equals destination and matches fold.
    pub fn decide_placement(
        state: &AgentPlacementStateView,
        command: &Self,
    ) -> Result<PlacementDecision<Self>, MoveAgentError> {
        let agent = command.stream_id.agent_id().to_string();
        let Some(current) = state.project_id() else {
            return Err(MoveAgentError::NotPlaced { agent });
        };
        if state.tenant().as_ref() != Some(command.stream_id.tenant())
            || state.agent_id().as_ref() != Some(command.stream_id.agent_id())
        {
            return Err(MoveAgentError::IdentityMismatch { agent });
        }
        if current != command.source_project_id {
            return Err(MoveAgentError::SourceMismatch { agent });
        }
        if command.source_project_id == command.project_id {
            return Ok(PlacementDecision::Confirm);
        }
        Ok(PlacementDecision::Append(Decision::event(placement_event(
            v1alpha1::AgentMoved {
                tenant: command.stream_id.tenant().to_proto().into(),
                agent_id: command.stream_id.agent_id().to_proto().into(),
                source_project_id: command.source_project_id.to_proto().into(),
                project_id: command.project_id.to_proto().into(),
            },
        ))))
    }
}

impl Decider for MoveAgent {
    type StreamId = PlacementStreamId;
    type State = AgentPlacementStateView;
    type Event = v1alpha1::AgentPlacementEvent;
    type DecideError = MoveAgentError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match Self::decide_placement(state, command)? {
            PlacementDecision::Append(decision) => Ok(decision),
            PlacementDecision::Confirm => Err(MoveAgentError::Confirm {
                agent: command.stream_id.agent_id().to_string(),
            }),
        }
    }
}

/// Removes the current Project affiliation of an Agent. Already-missing placement
/// confirms without an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveAgent {
    pub stream_id: PlacementStreamId,
    pub source_project_id: ProjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemoveAgentError {
    #[error("explicit source Project does not match current placement")]
    SourceMismatch { agent: String },
    #[error("command names a different tenant or Agent from this placement history")]
    IdentityMismatch { agent: String },
    /// Confirm-only outcome surfaced through [`Decider::decide`]. Prefer
    /// [`RemoveAgent::decide_placement`].
    #[error("agent has no hierarchy placement to remove")]
    Confirm { agent: String },
}

impl RemoveAgentError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::SourceMismatch { .. } => "AGENT_PLACEMENT_SOURCE_MISMATCH",
            Self::IdentityMismatch { .. } => "AGENT_PLACEMENT_IDENTITY_MISMATCH",
            Self::Confirm { .. } => "AGENT_PLACEMENT_CONFIRM",
        }
    }

    pub const fn is_confirm(&self) -> bool {
        matches!(self, Self::Confirm { .. })
    }
}

impl RemoveAgent {
    pub fn new(stream_id: PlacementStreamId, source_project_id: ProjectId) -> Self {
        Self {
            stream_id,
            source_project_id,
        }
    }

    /// Adapter entry: `Confirm` when the Agent is already missing.
    pub fn decide_placement(
        state: &AgentPlacementStateView,
        command: &Self,
    ) -> Result<PlacementDecision<Self>, RemoveAgentError> {
        let agent = command.stream_id.agent_id().to_string();
        let Some(current) = state.project_id() else {
            return Ok(PlacementDecision::Confirm);
        };
        if state.tenant().as_ref() != Some(command.stream_id.tenant())
            || state.agent_id().as_ref() != Some(command.stream_id.agent_id())
        {
            return Err(RemoveAgentError::IdentityMismatch { agent });
        }
        if current != command.source_project_id {
            return Err(RemoveAgentError::SourceMismatch { agent });
        }
        Ok(PlacementDecision::Append(Decision::event(placement_event(
            v1alpha1::AgentRemoved {
                tenant: command.stream_id.tenant().to_proto().into(),
                agent_id: command.stream_id.agent_id().to_proto().into(),
                source_project_id: command.source_project_id.to_proto().into(),
            },
        ))))
    }
}

impl Decider for RemoveAgent {
    type StreamId = PlacementStreamId;
    type State = AgentPlacementStateView;
    type Event = v1alpha1::AgentPlacementEvent;
    type DecideError = RemoveAgentError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match Self::decide_placement(state, command)? {
            PlacementDecision::Append(decision) => Ok(decision),
            PlacementDecision::Confirm => Err(RemoveAgentError::Confirm {
                agent: command.stream_id.agent_id().to_string(),
            }),
        }
    }
}
