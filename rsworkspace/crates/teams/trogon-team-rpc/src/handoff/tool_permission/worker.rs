use std::num::NonZeroU64;

use super::{Host, Operation, Proof, Tools, now, view};
use buffa::Message;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_peer::TrustedPeerOwner;
use trogon_team::tool_permission::{
    ConsumeToolPermission, ConsumeToolPermissionParams, RequestToolPermission, RequestToolPermissionParams,
    TOOL_PERMISSION_MAX_LIFETIME_MS, ToolPermissionPhase as Phase, ToolPermissionState, UnixMillis,
    WithdrawToolPermission,
};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::{
    ConsumeSessionToolPermissionRequest, ConsumeSessionToolPermissionResponse, GetSessionToolPermissionRequest,
    GetSessionToolPermissionResponse, RequestSessionToolPermissionRequest, RequestSessionToolPermissionResponse,
    WithdrawSessionToolPermissionRequest, WithdrawSessionToolPermissionResponse,
};

enum Action {
    Request,
    Get,
    Consume,
    Withdraw,
}

impl Host {
    pub(crate) async fn worker_tool_permission(
        &self,
        owner: &TrustedPeerOwner,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let tools = self.tools.as_ref().ok_or(Error::NotFound)?;
        let _guard = self.preparation.write().await;
        if !matches!(
            method,
            "RequestSessionToolPermission"
                | "GetSessionToolPermission"
                | "WithdrawSessionToolPermission"
                | "ConsumeSessionToolPermission"
        ) {
            return Err(Error::Denied);
        }
        let binding = self.binding(owner).await?;
        let invalid = |_| Error::InvalidInput;
        let (action, id, operation, proof, expected) = match method {
            "RequestSessionToolPermission" => {
                let r = RequestSessionToolPermissionRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    Action::Request,
                    r.handoff_id,
                    r.operation_id,
                    Proof::new(r.peer_id, r.connector_id, r.generation)?,
                    None,
                )
            }
            "GetSessionToolPermission" => {
                let r = GetSessionToolPermissionRequest::decode_from_slice(body).map_err(invalid)?;
                if r.project_id.as_option() != Some(&self.project) || r.team_id.value.as_deref() != Some(&binding.team)
                {
                    return Err(Error::Denied);
                }
                (
                    Action::Get,
                    r.handoff_id,
                    r.operation_id,
                    Proof::new(r.peer_id, r.connector_id, r.generation)?,
                    None,
                )
            }
            "ConsumeSessionToolPermission" => {
                let r = ConsumeSessionToolPermissionRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    Action::Consume,
                    r.handoff_id,
                    r.operation_id,
                    Proof::new(r.peer_id, r.connector_id, r.generation)?,
                    Some((r.request_id, r.expected_revision)),
                )
            }
            "WithdrawSessionToolPermission" => {
                let r = WithdrawSessionToolPermissionRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    Action::Withdraw,
                    r.handoff_id,
                    r.operation_id,
                    Proof::new(r.peer_id, r.connector_id, r.generation)?,
                    Some((r.request_id, r.expected_revision)),
                )
            }
            _ => return Err(Error::Denied),
        };
        let id = super::super::session_input::handoff(id.as_deref())?;
        let operation = operation.as_deref().ok_or(Error::InvalidInput)?;
        let verify = || self.live_tool(&binding.team, id, operation, Some((owner, &proof)));
        let op = verify().await?;
        let scope = op.stream.scope();
        let actor = CommandPrincipal::new(
            PrincipalKind::Agent,
            PrincipalId::new(scope.agent_id.as_str()).map_err(|_| Error::Denied)?,
        );
        let revision = || {
            let (request, revision) = expected.as_ref().ok_or(Error::InvalidInput)?;
            if request.as_deref() != Some(op.request_id.as_str()) {
                return Err(Error::Conflict);
            }
            revision.and_then(NonZeroU64::new).ok_or(Error::InvalidInput)
        };
        let mut state = tools.history.read(&op.stream).await?;
        let mut receipt = None;
        match action {
            Action::Request if state.revision().is_none() => state = tools.request(&op, &actor).await?,
            Action::Request | Action::Get => {}
            Action::Withdraw => {
                let command = WithdrawToolPermission::new(
                    op.stream.clone(),
                    revision()?,
                    scope.agent_id.clone(),
                    scope.caller_id.clone(),
                    scope.attachment_id.clone(),
                    now()?,
                );
                state = tools.history.withdraw(&command, &actor).await?;
            }
            Action::Consume => {
                let Phase::Approved { person_id, .. } = state.phase() else {
                    return Err(Error::Conflict);
                };
                receipt = Some(self.authorize_decider(&op, person_id).await?);
                let command = ConsumeToolPermission::new(ConsumeToolPermissionParams {
                    stream: op.stream.clone(),
                    expected_revision: revision()?,
                    agent_id: scope.agent_id.clone(),
                    caller_id: scope.caller_id.clone(),
                    attachment_id: scope.attachment_id.clone(),
                    now: now()?,
                });
                state = tools.history.consume(&command, &actor).await?;
            }
        }
        if verify().await? != op {
            return Err(Error::Denied);
        }
        if let Phase::Approved { person_id, .. } | Phase::Consumed { person_id, .. } = state.phase() {
            let current = self.authorize_decider(&op, person_id).await?;
            if receipt.as_ref().is_some_and(|before| before != &current) {
                return Err(Error::Denied);
            }
        }
        let at = now()?;
        if matches!(action, Action::Consume)
            && !matches!(state.phase(), Phase::Consumed { expires_at, .. } if *expires_at > at)
        {
            return Err(Error::Denied);
        }
        let permission = view::project(&op, &state, at)?.into();
        Ok(match action {
            Action::Request => RequestSessionToolPermissionResponse { permission }.encode_to_vec(),
            Action::Get => GetSessionToolPermissionResponse { permission }.encode_to_vec(),
            Action::Consume => ConsumeSessionToolPermissionResponse { permission }.encode_to_vec(),
            Action::Withdraw => WithdrawSessionToolPermissionResponse { permission }.encode_to_vec(),
        })
    }
}

impl Tools {
    async fn request(&self, op: &Operation, actor: &CommandPrincipal) -> Result<ToolPermissionState, Error> {
        let at = now()?;
        let deadline = op
            .expires_at_ms
            .min(at.get().saturating_add(TOOL_PERMISSION_MAX_LIFETIME_MS));
        let command = RequestToolPermission::new(RequestToolPermissionParams {
            stream: op.stream.clone(),
            agent_id: op.stream.scope().agent_id.clone(),
            now: at,
            expires_at: UnixMillis::new(deadline),
        });
        self.history.request(&command, actor).await
    }
}
