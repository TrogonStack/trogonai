use std::ops::Deref;

use buffa::MessageField;
use buffa_types::google::protobuf::Empty;
use trogon_decider::{Evolve, StateSnapshot};
use trogonai_proto::hierarchy_agent_placements::{
    AgentPlacementEventCase, AgentPlacementStateCase, agents_v1alpha1, hierarchy_v1alpha1, projects_v1alpha1,
    state_v1alpha1 as state, v1alpha1,
};

use crate::ids::{AgentId, ProjectId, TenantId};

/// Replayed state of one Agent placement stream: current Project, if any.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AgentPlacementStateView(state::State);

impl AgentPlacementStateView {
    /// Whether the Agent currently holds a Project affiliation.
    pub fn is_placed(&self) -> bool {
        matches!(self.0.state, Some(AgentPlacementStateCase::Placed(_)))
    }

    /// Folded placement facts when currently placed.
    pub fn placed(&self) -> Option<&state::PlacedAgent> {
        match self.0.state.as_ref() {
            Some(AgentPlacementStateCase::Placed(placed)) => Some(placed),
            _ => None,
        }
    }

    pub fn tenant(&self) -> Option<TenantId> {
        self.placed()
            .and_then(|placed| placed.tenant.as_option())
            .and_then(|id| TenantId::try_from(id).ok())
    }

    pub fn agent_id(&self) -> Option<AgentId> {
        self.placed()
            .and_then(|placed| placed.agent_id.as_option())
            .and_then(|id| AgentId::try_from(id).ok())
    }

    pub fn project_id(&self) -> Option<ProjectId> {
        self.placed()
            .and_then(|placed| placed.project_id.as_option())
            .and_then(|id| ProjectId::try_from(id).ok())
    }
}

impl Deref for AgentPlacementStateView {
    type Target = state::State;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<state::State> for AgentPlacementStateView {
    fn from(value: state::State) -> Self {
        Self(value)
    }
}

impl From<AgentPlacementStateView> for state::State {
    fn from(value: AgentPlacementStateView) -> Self {
        value.0
    }
}

impl AsRef<state::State> for AgentPlacementStateView {
    fn as_ref(&self) -> &state::State {
        &self.0
    }
}

impl StateSnapshot for AgentPlacementStateView {
    type Payload = state::State;
}

/// A history no valid command could have produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("agent placement event carries no event case")]
    MissingEvent,
    #[error("agent placement event is missing {0}")]
    MissingField(&'static str),
    #[error("agent placement event carries an invalid {0}")]
    InvalidId(&'static str),
    #[error("agent placement is already established")]
    AlreadyPlaced,
    #[error("agent placement event arrived while the Agent is not placed")]
    NotPlaced,
    #[error("agent placement event names another tenant or Agent")]
    IdentityMismatch,
    #[error("agent placement move or remove does not start from the current project")]
    SourceMismatch,
    #[error("agent placement move keeps the same project")]
    SameProject,
}

impl Evolve<v1alpha1::AgentPlacementEvent> for AgentPlacementStateView {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::AgentPlacementEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
    }
}

macro_rules! req {
    ($field:expr, $name:literal) => {
        $field.as_option().ok_or(EvolveError::MissingField($name))?
    };
}

fn same_id<T>(left: Option<&T>, right: &T) -> bool
where
    T: PartialEq,
{
    left == Some(right)
}

fn missing_state() -> state::State {
    state::State {
        state: Some(Empty::default().into()),
    }
}

fn placed_state(
    tenant: hierarchy_v1alpha1::NodeId,
    agent_id: agents_v1alpha1::AgentId,
    project_id: projects_v1alpha1::ProjectId,
) -> state::State {
    state::State {
        state: Some(
            state::PlacedAgent {
                tenant: MessageField::some(tenant),
                agent_id: MessageField::some(agent_id),
                project_id: MessageField::some(project_id),
            }
            .into(),
        ),
    }
}

pub fn evolve(state: state::State, event: &v1alpha1::AgentPlacementEvent) -> Result<state::State, EvolveError> {
    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
    match case {
        AgentPlacementEventCase::AgentPlaced(placed) => {
            if matches!(state.state, Some(AgentPlacementStateCase::Placed(_))) {
                return Err(EvolveError::AlreadyPlaced);
            }
            let tenant = req!(placed.tenant, "tenant").clone();
            let agent_id = req!(placed.agent_id, "agent_id").clone();
            let project_id = req!(placed.project_id, "project_id").clone();
            TenantId::try_from(&tenant).map_err(|_| EvolveError::InvalidId("tenant"))?;
            AgentId::try_from(&agent_id).map_err(|_| EvolveError::InvalidId("agent_id"))?;
            ProjectId::try_from(&project_id).map_err(|_| EvolveError::InvalidId("project_id"))?;
            Ok(placed_state(tenant, agent_id, project_id))
        }
        AgentPlacementEventCase::AgentMoved(moved) => {
            let Some(AgentPlacementStateCase::Placed(current)) = state.state.as_ref() else {
                return Err(EvolveError::NotPlaced);
            };
            let tenant = req!(moved.tenant, "tenant");
            let agent_id = req!(moved.agent_id, "agent_id");
            let source_project_id = req!(moved.source_project_id, "source_project_id");
            let project_id = req!(moved.project_id, "project_id");
            if !same_id(current.tenant.as_option(), tenant) || !same_id(current.agent_id.as_option(), agent_id) {
                return Err(EvolveError::IdentityMismatch);
            }
            if !same_id(current.project_id.as_option(), source_project_id) {
                return Err(EvolveError::SourceMismatch);
            }
            ProjectId::try_from(project_id).map_err(|_| EvolveError::InvalidId("project_id"))?;
            if source_project_id == project_id {
                return Err(EvolveError::SameProject);
            }
            Ok(placed_state(tenant.clone(), agent_id.clone(), project_id.clone()))
        }
        AgentPlacementEventCase::AgentRemoved(removed) => {
            let Some(AgentPlacementStateCase::Placed(current)) = state.state.as_ref() else {
                return Err(EvolveError::NotPlaced);
            };
            let tenant = req!(removed.tenant, "tenant");
            let agent_id = req!(removed.agent_id, "agent_id");
            let source_project_id = req!(removed.source_project_id, "source_project_id");
            if !same_id(current.tenant.as_option(), tenant) || !same_id(current.agent_id.as_option(), agent_id) {
                return Err(EvolveError::IdentityMismatch);
            }
            if !same_id(current.project_id.as_option(), source_project_id) {
                return Err(EvolveError::SourceMismatch);
            }
            Ok(missing_state())
        }
    }
}
