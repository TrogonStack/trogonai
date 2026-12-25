//! Decodes a request, runs its command against the project's stream and, once
//! it is committed, brings the membership bucket up to it before answering, so
//! an accepted grant or revoke is visible to the Agent Vault service already.

use std::error::Error;
use std::fmt::Display;
use std::sync::Arc;

use buffa::Message as _;
use trogon_decider::{Decider, EvolveError};
use trogon_decider_runtime::{
    AppendFailure, CommandAuthorizer, CommandExecution, CommandPrincipal, EventDecode, EventEncode, EventIdentity,
    EventType, StreamAppend, StreamRead,
};
use trogon_project_membership_domain::{
    EstablishProjectMembership, GrantProjectRole, PrincipalId, ProjectId, ProjectRole, RevokeProjectRole,
};
use trogonai_proto::project_memberships::ProjectMembershipRequestCase;
use trogonai_proto::project_memberships::service_v1alpha1 as proto;

use crate::authorization::{MembershipAuthorizer, MembershipCommand};
use crate::constants::CONFLICT_RETRIES;
use crate::error::{Refusal, ServiceError, map_command_error};
use crate::projector::MembershipProjector;

/// An event store that serves the project membership streams.
pub trait MembershipStore: StreamRead<ProjectId> + StreamAppend<ProjectId> + Send + Sync + 'static {}

impl<T> MembershipStore for T where T: StreamRead<ProjectId> + StreamAppend<ProjectId> + Send + Sync + 'static {}

struct Inner<S> {
    store: S,
    projector: Arc<MembershipProjector>,
}

pub struct MembershipService<S> {
    inner: Arc<Inner<S>>,
}

impl<S> Clone for MembershipService<S> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

fn invalid(error: impl Display) -> ServiceError {
    ServiceError::InvalidRequest(error.to_string())
}

impl<S: MembershipStore> MembershipService<S> {
    pub fn new(store: S, projector: MembershipProjector) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                projector: Arc::new(projector),
            }),
        }
    }

    /// The projector that keeps the membership bucket current.
    pub fn projector(&self) -> Arc<MembershipProjector> {
        Arc::clone(&self.inner.projector)
    }

    /// Decodes and runs one command, answering with the project it changed.
    pub async fn execute(
        &self,
        caller: &CommandPrincipal,
        payload: &[u8],
    ) -> Result<proto::ProjectMembershipAccepted, ServiceError> {
        let request = proto::ProjectMembershipRequest::decode_from_slice(payload)
            .map_err(|error| invalid(format!("payload is not a ProjectMembershipRequest: {error}")))?;
        let command = request
            .command
            .ok_or_else(|| invalid("ProjectMembershipRequest carries no command"))?;
        let project_id = match command {
            ProjectMembershipRequestCase::EstablishMembership(request) => {
                let command = EstablishProjectMembership {
                    project_id: ProjectId::parse(request.project_id).map_err(invalid)?,
                    administrator: PrincipalId::parse(request.administrator_principal_id).map_err(invalid)?,
                };
                self.run(&command, caller).await?;
                command.project_id
            }
            ProjectMembershipRequestCase::GrantRole(request) => {
                let command = GrantProjectRole {
                    project_id: ProjectId::parse(request.project_id).map_err(invalid)?,
                    principal: PrincipalId::parse(request.principal_id).map_err(invalid)?,
                    role: ProjectRole::try_from(&request.role).map_err(invalid)?,
                    granted_by: PrincipalId::parse(caller.id().as_str()).map_err(invalid)?,
                };
                self.run(&command, caller).await?;
                command.project_id
            }
            ProjectMembershipRequestCase::RevokeRole(request) => {
                let command = RevokeProjectRole {
                    project_id: ProjectId::parse(request.project_id).map_err(invalid)?,
                    principal: PrincipalId::parse(request.principal_id).map_err(invalid)?,
                    revoked_by: PrincipalId::parse(caller.id().as_str()).map_err(invalid)?,
                };
                self.run(&command, caller).await?;
                command.project_id
            }
        };
        // The command is committed. A failed catch-up is not the caller's
        // failure and a retry would be refused; the projector's tick repairs it.
        if let Err(error) = self.inner.projector.catch_up().await {
            tracing::warn!(%error, "the membership bucket will catch up on the next tick");
        }
        Ok(proto::ProjectMembershipAccepted {
            project_id: Some(project_id.as_str().to_owned()),
        })
    }

    async fn run<C>(&self, command: &C, principal: &CommandPrincipal) -> Result<(), ServiceError>
    where
        C: Decider<StreamId = ProjectId> + Sync + MembershipCommand,
        C::State: Send,
        C::DecideError: Refusal,
        C::Event: Clone + EventType + EventIdentity + EventEncode + EventDecode,
        MembershipAuthorizer: CommandAuthorizer<C>,
        EvolveError<C>: Display,
        <C::Event as EventType>::Error: Error + Send + Sync + 'static,
        <C::Event as EventEncode>::Error: Error + Send + Sync + 'static,
        <C::Event as EventDecode>::Error: Error + Send + Sync + 'static,
    {
        let store = &self.inner.store;
        CommandExecution::new(store, command)
            .with_principal(principal.clone())
            .with_authorizer(MembershipAuthorizer)
            .with_conflict_retry(CONFLICT_RETRIES)
            .execute()
            .await
            .map(|_| ())
            .map_err(|error| {
                map_command_error(error, |append| {
                    <S as StreamAppend<ProjectId>>::classify_append_failure(store, append)
                        == AppendFailure::WriteConflict
                })
            })
    }
}
