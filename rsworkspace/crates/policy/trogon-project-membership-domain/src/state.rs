use std::ops::Deref;

use buffa::MessageField;
use trogon_decider::{Evolve, StateSnapshot, Terminal};
use trogonai_proto::project_memberships::{ProjectMembershipEventCase, state_v1alpha1 as state, v1alpha1};

use crate::ids::{PrincipalId, ProjectId};
use crate::role::ProjectRole;

/// Replayed state of one project's membership stream: who holds which role.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProjectMembershipStateView(state::ProjectMembershipState);

impl ProjectMembershipStateView {
    /// Whether a `ProjectMembershipEstablished` exists on this stream.
    pub fn exists(&self) -> bool {
        self.0.project_id.is_set()
    }

    pub fn project_id(&self) -> Option<ProjectId> {
        self.0
            .project_id
            .as_option()
            .and_then(|id| ProjectId::try_from(id).ok())
    }

    pub fn role_of(&self, principal: &PrincipalId) -> Option<ProjectRole> {
        self.0
            .members
            .iter()
            .find(|member| member.principal_id.as_option().is_some_and(|id| principal.matches(id)))
            .and_then(|member| member.role.as_ref())
            .and_then(|role| ProjectRole::try_from(role).ok())
    }

    pub fn is_administrator(&self, principal: &PrincipalId) -> bool {
        self.role_of(principal).is_some_and(ProjectRole::is_administrator)
    }

    pub fn administrator_count(&self) -> usize {
        self.0
            .members
            .iter()
            .filter(|member| {
                member
                    .role
                    .as_ref()
                    .and_then(|role| ProjectRole::try_from(role).ok())
                    .is_some_and(ProjectRole::is_administrator)
            })
            .count()
    }
}

impl Deref for ProjectMembershipStateView {
    type Target = state::ProjectMembershipState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<state::ProjectMembershipState> for ProjectMembershipStateView {
    fn from(value: state::ProjectMembershipState) -> Self {
        Self(value)
    }
}

impl From<ProjectMembershipStateView> for state::ProjectMembershipState {
    fn from(value: ProjectMembershipStateView) -> Self {
        value.0
    }
}

impl AsRef<state::ProjectMembershipState> for ProjectMembershipStateView {
    fn as_ref(&self) -> &state::ProjectMembershipState {
        &self.0
    }
}

impl StateSnapshot for ProjectMembershipStateView {
    type Payload = state::ProjectMembershipState;
}

/// A history no valid command could have produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("project membership event carries no event case")]
    MissingEvent,
    #[error("project membership event is missing {0}")]
    MissingField(&'static str),
    #[error("project membership is already established")]
    AlreadyEstablished,
    #[error("project membership event arrived before ProjectMembershipEstablished")]
    NotEstablished,
    #[error("project membership event names another project")]
    ForeignProject,
    #[error("project membership event carries a role that is not a role")]
    UnknownRole,
    #[error("principal holds no role to revoke")]
    NotAMember,
}

impl Terminal for ProjectMembershipStateView {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        None
    }
}

impl Evolve<v1alpha1::ProjectMembershipEvent> for ProjectMembershipStateView {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::ProjectMembershipEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
    }
}

macro_rules! req {
    ($field:expr, $name:literal) => {
        $field.as_option().ok_or(EvolveError::MissingField($name))?
    };
}

fn upsert(state: &mut state::ProjectMembershipState, principal: &v1alpha1::PrincipalId, role: ProjectRole) {
    let role = Some(role.to_proto());
    match state
        .members
        .iter_mut()
        .find(|member| member.principal_id.as_option() == Some(principal))
    {
        Some(member) => member.role = role,
        None => state.members.push(state::ProjectMember {
            principal_id: MessageField::some(principal.clone()),
            role,
        }),
    }
}

pub fn evolve(
    mut state: state::ProjectMembershipState,
    event: &v1alpha1::ProjectMembershipEvent,
) -> Result<state::ProjectMembershipState, EvolveError> {
    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
    if let ProjectMembershipEventCase::ProjectMembershipEstablished(established) = case {
        if state.project_id.is_set() {
            return Err(EvolveError::AlreadyEstablished);
        }
        let project_id = req!(established.project_id, "project_id");
        let administrator = req!(established.administrator, "administrator");
        state.project_id = MessageField::some(project_id.clone());
        upsert(&mut state, administrator, ProjectRole::Administrator);
        return Ok(state);
    }
    if !state.project_id.is_set() {
        return Err(EvolveError::NotEstablished);
    }
    match case {
        ProjectMembershipEventCase::ProjectMembershipEstablished(_) => return Err(EvolveError::AlreadyEstablished),
        ProjectMembershipEventCase::ProjectRoleGranted(granted) => {
            if granted.project_id.as_option() != state.project_id.as_option() {
                return Err(EvolveError::ForeignProject);
            }
            let principal = req!(granted.principal_id, "principal_id");
            let role = ProjectRole::try_from(&granted.role).map_err(|_| EvolveError::UnknownRole)?;
            upsert(&mut state, principal, role);
        }
        ProjectMembershipEventCase::ProjectRoleRevoked(revoked) => {
            if revoked.project_id.as_option() != state.project_id.as_option() {
                return Err(EvolveError::ForeignProject);
            }
            let principal = req!(revoked.principal_id, "principal_id");
            let before = state.members.len();
            state
                .members
                .retain(|member| member.principal_id.as_option() != Some(principal));
            if state.members.len() == before {
                return Err(EvolveError::NotAMember);
            }
        }
    }
    Ok(state)
}
