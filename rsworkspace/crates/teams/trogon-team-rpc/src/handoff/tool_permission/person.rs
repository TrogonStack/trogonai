use std::num::NonZeroU64;

use buffa::Message;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_team::tool_permission::{DecideToolPermission, DecideToolPermissionParams, PersonId};
use trogon_team_nats::SessionToolGrantReceipt;
use trogon_team_service::{TeamCaller, TeamServiceError as Error};
use trogonai_proto::teams::{
    DecideSessionToolPermissionRequest, DecideSessionToolPermissionResponse, GetSessionToolPermissionRequest,
    GetSessionToolPermissionResponse, TeamId, TeamScope, TenantId,
};

use super::{Host, Operation, now, view};

impl Host {
    pub(crate) async fn person_tool_permission(
        &self,
        caller: &TeamCaller,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let tools = self.tools.as_ref().ok_or(Error::NotFound)?;
        if caller.tenant().value != self.tenant.as_str() || caller.principal().kind() != PrincipalKind::Person {
            return Err(Error::Denied);
        }
        let invalid = |_| Error::InvalidInput;
        let (project, team, id, operation, decision) = match method {
            "GetSessionToolPermission" => {
                let get = GetSessionToolPermissionRequest::decode_from_slice(body).map_err(invalid)?;
                if get.peer_id.is_some() || get.connector_id.is_some() || get.generation.is_some() {
                    return Err(Error::InvalidInput);
                }
                (get.project_id, get.team_id, get.handoff_id, get.operation_id, None)
            }
            "DecideSessionToolPermission" => {
                let d = DecideSessionToolPermissionRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    d.project_id.clone(),
                    d.team_id.clone(),
                    d.handoff_id.clone(),
                    d.operation_id.clone(),
                    Some(d),
                )
            }
            _ => return Err(Error::Denied),
        };
        if project.as_option() != Some(&self.project) {
            return Err(Error::Denied);
        }
        let team = team.value.as_deref().ok_or(Error::InvalidInput)?;
        let id = super::super::session_input::handoff(id.as_deref())?;
        let operation = operation.as_deref().ok_or(Error::InvalidInput)?;
        let _guard = self.preparation.write().await;
        let verify = || self.live_tool(team, id, operation, None);
        let scope = Self::tool_team(caller.tenant(), &self.project, team);
        self.admin(caller, &scope).await?;
        let op = verify().await?;
        let receipt = tools.grants.resolve(caller, op.stream.scope()).await?;
        let state = if let Some(d) = decision.as_ref() {
            if d.request_id.as_deref() != Some(op.request_id.as_str()) {
                return Err(Error::Conflict);
            }
            let command = DecideToolPermission::new(DecideToolPermissionParams {
                stream: op.stream.clone(),
                expected_revision: d
                    .expected_revision
                    .and_then(NonZeroU64::new)
                    .ok_or(Error::InvalidInput)?,
                person_id: PersonId::new(caller.principal().id().as_str()).map_err(|_| Error::Denied)?,
                authorized: true,
                decision: view::decision(d.decision.as_deref())?,
                now: now()?,
            });
            tools.history.decide(&command, caller.principal()).await?
        } else {
            tools.history.read(&op.stream).await?
        };
        if verify().await? != op {
            return Err(Error::Denied);
        }
        self.admin(caller, &scope).await?;
        tools.grants.require(caller, &receipt).await?;
        let permission = view::project(&op, &state, now()?)?.into();
        if decision.is_some() {
            Ok(DecideSessionToolPermissionResponse { permission }.encode_to_vec())
        } else {
            Ok(GetSessionToolPermissionResponse { permission }.encode_to_vec())
        }
    }

    fn tool_team(tenant: &TenantId, project: &trogonai_proto::teams::ProjectId, team: &str) -> TeamScope {
        TeamScope {
            tenant_id: tenant.clone().into(),
            project_id: project.clone().into(),
            team_id: TeamId {
                value: Some(team.to_owned()),
            }
            .into(),
        }
    }

    pub(super) async fn authorize_decider(
        &self,
        op: &Operation,
        person: &PersonId,
    ) -> Result<SessionToolGrantReceipt, Error> {
        let tools = self.tools.as_ref().ok_or(Error::NotFound)?;
        let tenant = TenantId {
            value: self.tenant.as_str().to_owned(),
        };
        let caller = TeamCaller::new(
            tenant.clone(),
            CommandPrincipal::new(
                PrincipalKind::Person,
                PrincipalId::new(person.as_str()).map_err(|_| Error::InvalidHistory)?,
            ),
        );
        self.admin(
            &caller,
            &Self::tool_team(&tenant, &self.project, &op.stream.scope().team_id),
        )
        .await?;
        tools.grants.resolve(&caller, op.stream.scope()).await
    }
}
