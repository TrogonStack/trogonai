//! The three membership commands. All are decided against the one project
//! stream with `StreamUnchanged`, so two concurrent
//! revokes of the last two administrators cannot both succeed.

use std::num::NonZeroU64;

use trogon_decider::{Active, Decider, Decision, SnapshotCadence, WritePrecondition};
use trogonai_proto::project_memberships::v1alpha1;

use crate::ids::{PrincipalId, ProjectId};
use crate::role::ProjectRole;
use crate::state::ProjectMembershipStateView;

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

fn membership_event(
    payload: impl Into<trogonai_proto::project_memberships::ProjectMembershipEventCase>,
) -> v1alpha1::ProjectMembershipEvent {
    v1alpha1::ProjectMembershipEvent {
        event: Some(payload.into()),
    }
}

/// Seats the first administrator of a project. Issued only by the platform
/// process that applies `ProjectCreated`, on behalf of the project's creator
/// (ADR#0066, ADR#0120); the service refuses every other caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstablishProjectMembership {
    pub project_id: ProjectId,
    pub administrator: PrincipalId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EstablishProjectMembershipError {
    #[error("membership of project '{project_id}' is already established")]
    AlreadyEstablished { project_id: ProjectId },
}

impl EstablishProjectMembershipError {
    /// Stable reason code within [`crate::PROJECT_MEMBERSHIP_ERROR_DOMAIN`].
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::AlreadyEstablished { .. } => "MEMBERSHIP_ALREADY_ESTABLISHED",
        }
    }
}

impl Decider for EstablishProjectMembership {
    type StreamId = ProjectId;
    type State = ProjectMembershipStateView;
    type Event = v1alpha1::ProjectMembershipEvent;
    type DecideError = EstablishProjectMembershipError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.project_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.exists() {
            return Err(EstablishProjectMembershipError::AlreadyEstablished {
                project_id: command.project_id.clone(),
            });
        }
        Ok(Decision::event(membership_event(
            v1alpha1::ProjectMembershipEstablished {
                project_id: command.project_id.to_proto().into(),
                administrator: command.administrator.to_proto().into(),
            },
        )))
    }
}

/// Gives `principal` `role` on the project, replacing a role it already holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantProjectRole {
    pub project_id: ProjectId,
    pub principal: PrincipalId,
    pub role: ProjectRole,
    /// The caller; must be a current administrator.
    pub granted_by: PrincipalId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GrantProjectRoleError {
    #[error("membership of project '{project_id}' is not established")]
    NotEstablished { project_id: ProjectId },
    #[error("principal '{principal}' is not an administrator of project '{project_id}'")]
    NotAdministrator {
        project_id: ProjectId,
        principal: PrincipalId,
    },
    #[error("principal '{principal}' already holds that role on project '{project_id}'")]
    AlreadyHeld {
        project_id: ProjectId,
        principal: PrincipalId,
    },
    #[error("project '{project_id}' cannot lose its last administrator")]
    LastAdministrator { project_id: ProjectId },
}

impl GrantProjectRoleError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotEstablished { .. } => "MEMBERSHIP_NOT_ESTABLISHED",
            Self::NotAdministrator { .. } => "NOT_PROJECT_ADMINISTRATOR",
            Self::AlreadyHeld { .. } => "ROLE_ALREADY_HELD",
            Self::LastAdministrator { .. } => "LAST_ADMINISTRATOR",
        }
    }
}

impl Decider for GrantProjectRole {
    type StreamId = ProjectId;
    type State = ProjectMembershipStateView;
    type Event = v1alpha1::ProjectMembershipEvent;
    type DecideError = GrantProjectRoleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.project_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let project_id = command.project_id.clone();
        if !state.exists() {
            return Err(GrantProjectRoleError::NotEstablished { project_id });
        }
        if !state.is_administrator(&command.granted_by) {
            return Err(GrantProjectRoleError::NotAdministrator {
                project_id,
                principal: command.granted_by.clone(),
            });
        }
        let held = state.role_of(&command.principal);
        if held == Some(command.role) {
            return Err(GrantProjectRoleError::AlreadyHeld {
                project_id,
                principal: command.principal.clone(),
            });
        }
        let demotes_last = held.is_some_and(ProjectRole::is_administrator)
            && !command.role.is_administrator()
            && state.administrator_count() == 1;
        if demotes_last {
            return Err(GrantProjectRoleError::LastAdministrator { project_id });
        }
        Ok(Decision::event(membership_event(v1alpha1::ProjectRoleGranted {
            project_id: command.project_id.to_proto().into(),
            principal_id: command.principal.to_proto().into(),
            role: command.role.to_proto(),
        })))
    }
}

/// Removes every role `principal` holds on the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeProjectRole {
    pub project_id: ProjectId,
    pub principal: PrincipalId,
    /// The caller; must be a current administrator.
    pub revoked_by: PrincipalId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RevokeProjectRoleError {
    #[error("membership of project '{project_id}' is not established")]
    NotEstablished { project_id: ProjectId },
    #[error("principal '{principal}' is not an administrator of project '{project_id}'")]
    NotAdministrator {
        project_id: ProjectId,
        principal: PrincipalId,
    },
    #[error("principal '{principal}' holds no role on project '{project_id}'")]
    NotAMember {
        project_id: ProjectId,
        principal: PrincipalId,
    },
    #[error("project '{project_id}' cannot lose its last administrator")]
    LastAdministrator { project_id: ProjectId },
}

impl RevokeProjectRoleError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotEstablished { .. } => "MEMBERSHIP_NOT_ESTABLISHED",
            Self::NotAdministrator { .. } => "NOT_PROJECT_ADMINISTRATOR",
            Self::NotAMember { .. } => "NOT_A_MEMBER",
            Self::LastAdministrator { .. } => "LAST_ADMINISTRATOR",
        }
    }
}

impl Decider for RevokeProjectRole {
    type StreamId = ProjectId;
    type State = ProjectMembershipStateView;
    type Event = v1alpha1::ProjectMembershipEvent;
    type DecideError = RevokeProjectRoleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.project_id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let project_id = command.project_id.clone();
        if !state.exists() {
            return Err(RevokeProjectRoleError::NotEstablished { project_id });
        }
        if !state.is_administrator(&command.revoked_by) {
            return Err(RevokeProjectRoleError::NotAdministrator {
                project_id,
                principal: command.revoked_by.clone(),
            });
        }
        let Some(held) = state.role_of(&command.principal) else {
            return Err(RevokeProjectRoleError::NotAMember {
                project_id,
                principal: command.principal.clone(),
            });
        };
        if held.is_administrator() && state.administrator_count() == 1 {
            return Err(RevokeProjectRoleError::LastAdministrator { project_id });
        }
        Ok(Decision::event(membership_event(v1alpha1::ProjectRoleRevoked {
            project_id: command.project_id.to_proto().into(),
            principal_id: command.principal.to_proto().into(),
        })))
    }
}
