use std::{collections::BTreeSet, ops::Deref};

use buffa::MessageField;
use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_project_memberships_proto::{
    ProjectMembershipEventCase, projects_v1alpha1, state_v1alpha1 as state, v1alpha1,
};

use crate::ids::{IdError, PrincipalId, ProjectId};
use crate::role::ProjectRole;

/// Replayed state of one project's membership stream: who holds which role.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "state::ProjectMembershipState")]
pub struct ProjectMembershipStateView(state::ProjectMembershipState);

impl ProjectMembershipStateView {
    /// Whether a `ProjectMembershipEstablished` exists on this stream.
    pub fn exists(&self) -> bool {
        self.0.project_id.is_set()
    }

    fn require_project(&self, project: Option<&projects_v1alpha1::ProjectId>) -> Result<(), EvolveError> {
        let established = self.0.project_id.as_option().ok_or(EvolveError::NotEstablished)?;
        if project.ok_or(EvolveError::MissingField("project_id"))? != established {
            return Err(EvolveError::ForeignProject);
        }
        Ok(())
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
            .filter(|member| member.role == Some(ProjectRole::Administrator.to_proto()))
            .count()
    }

    pub(crate) fn last_administrator(&self, held: ProjectRole) -> bool {
        held.is_administrator() && self.administrator_count() == 1
    }
}

impl Deref for ProjectMembershipStateView {
    type Target = state::ProjectMembershipState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state::ProjectMembershipState> for ProjectMembershipStateView {
    type Error = EvolveError;

    fn try_from(value: state::ProjectMembershipState) -> Result<Self, Self::Error> {
        let Some(project) = value.project_id.as_option() else {
            return if value.members.is_empty() {
                Ok(Self(value))
            } else {
                Err(EvolveError::NotEstablished)
            };
        };
        ProjectId::try_from(project)?;
        let mut principals = BTreeSet::new();
        let mut has_admin = false;
        for member in &value.members {
            let principal = member
                .principal_id
                .as_option()
                .ok_or(EvolveError::MissingField("principal_id"))?;
            if !principals.insert(PrincipalId::try_from(principal)?) {
                return Err(EvolveError::DuplicatePrincipal);
            }
            let role = member.role.as_ref().ok_or(EvolveError::MissingField("role"))?;
            has_admin |= ProjectRole::try_from(role)
                .map_err(|_| EvolveError::UnknownRole)?
                .is_administrator();
        }
        if !has_admin {
            return Err(EvolveError::MissingAdministrator);
        }
        Ok(Self(value))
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

/// A snapshot or history no valid command could have produced.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error(transparent)]
    InvalidId(#[from] IdError),
    #[error("more than one role for the same principal")]
    DuplicatePrincipal,
    #[error("established project membership has no administrator")]
    MissingAdministrator,
    #[error("project membership event carries no event case")]
    MissingEvent,
    #[error("project membership is missing {0}")]
    MissingField(&'static str),
    #[error("project membership is already established")]
    AlreadyEstablished,
    #[error("project membership has not been established")]
    NotEstablished,
    #[error("project membership event names another project")]
    ForeignProject,
    #[error("project membership contains an unknown role")]
    UnknownRole,
    #[error("principal holds no role to revoke")]
    NotAMember,
}

impl Terminal for ProjectMembershipStateView {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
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

impl Evolve<v1alpha1::ProjectMembershipEvent> for ProjectMembershipStateView {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::ProjectMembershipEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
        match case {
            ProjectMembershipEventCase::ProjectMembershipEstablished(established) => {
                if state.exists() {
                    return Err(EvolveError::AlreadyEstablished);
                }
                let project_id = established
                    .project_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("project_id"))?;
                let administrator = established
                    .administrator
                    .as_option()
                    .ok_or(EvolveError::MissingField("administrator"))?;
                ProjectId::try_from(project_id)?;
                PrincipalId::try_from(administrator)?;
                state.0.project_id = MessageField::some(project_id.clone());
                upsert(&mut state.0, administrator, ProjectRole::Administrator);
            }
            ProjectMembershipEventCase::ProjectRoleGranted(granted) => {
                state.require_project(granted.project_id.as_option())?;
                let principal = granted
                    .principal_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("principal_id"))?;
                let id = PrincipalId::try_from(principal)?;
                let role = ProjectRole::try_from(&granted.role).map_err(|_| EvolveError::UnknownRole)?;
                if !role.is_administrator() && state.role_of(&id).is_some_and(|held| state.last_administrator(held)) {
                    return Err(EvolveError::MissingAdministrator);
                }
                upsert(&mut state.0, principal, role);
            }
            ProjectMembershipEventCase::ProjectRoleRevoked(revoked) => {
                state.require_project(revoked.project_id.as_option())?;
                let principal = revoked
                    .principal_id
                    .as_option()
                    .ok_or(EvolveError::MissingField("principal_id"))?;
                let id = PrincipalId::try_from(principal)?;
                let held = state.role_of(&id).ok_or(EvolveError::NotAMember)?;
                if state.last_administrator(held) {
                    return Err(EvolveError::MissingAdministrator);
                }
                state
                    .0
                    .members
                    .retain(|member| member.principal_id.as_option() != Some(principal));
            }
        }
        Ok(state)
    }
}
