mod deferred;
mod delegation;
mod direct;
mod prepare;
mod review;
mod role_send;
mod status;

use buffa::Enumeration;
use grpc_nats_micro::{ServiceErrorCode, ServiceFault};
use trogon_peer::TrustedPeerOwner;
use trogon_peer_nats::PeerRpcOperation;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::{
    google::rpc::{Code, Status},
    peers::v1alpha1 as peer,
};

use super::{
    Application, Host,
    directory::{Binding, Directory},
};

fn fault(error: Error) -> ServiceFault {
    let (code, message) = match error {
        Error::Unavailable | Error::InvalidHistory | Error::HistoryLimit => {
            (Code::UNAVAILABLE, "managed peer authority unavailable")
        }
        Error::Conflict => (Code::FAILED_PRECONDITION, "handoff suspended"),
        _ => (Code::PERMISSION_DENIED, "managed peer operation denied"),
    };
    service_fault(code, message)
}

fn service_fault(code: Code, message: &'static str) -> ServiceFault {
    ServiceFault::with_code(
        ServiceErrorCode::new(code.to_i32()).unwrap_or(ServiceErrorCode::INTERNAL),
        Status {
            message: message.into(),
            ..Default::default()
        },
    )
}

impl Host {
    async fn permit(&self, owner: &TrustedPeerOwner) -> Result<(Binding, Directory, Application), ServiceFault> {
        let binding = self.binding(owner).await.map_err(fault)?;
        let directory = self.direct_directory(&binding).await.map_err(fault)?;
        if directory
            .target(binding.identity.peer_id().as_str())
            .map(|member| &member.binding)
            != Some(&binding)
        {
            return Err(fault(Error::Denied));
        }
        let policy = directory.policy(&binding).map_err(fault)?;
        Ok((binding, directory, self.application(policy)))
    }

    // Lease and acknowledgment commands touch only the caller's stream.
    // Do not replay every Team history on every heartbeat.
    async fn local_application(&self, owner: &TrustedPeerOwner) -> Result<Application, ServiceFault> {
        let binding = self.binding(owner).await.map_err(fault)?;
        let history = self
            .store
            .history(binding.identity.peer_id())
            .await
            .map_err(|_| fault(Error::Unavailable))?;
        let facts = history.enrollment().ok_or_else(|| fault(Error::Denied))?;
        if facts.identity() != &binding.identity || facts.collaboration() != &binding.collaboration {
            return Err(fault(Error::Denied));
        }
        let policy = Directory(Vec::new()).policy(&binding).map_err(fault)?;
        Ok(self.application(policy))
    }

    async fn active(&self, team: &str, id: &str) -> Result<trogon_team_nats::ControlState, ServiceFault> {
        let state = self
            .controls
            .read(&self.project.value, team, id)
            .await
            .map_err(|_| fault(Error::Unavailable))?;
        if state.status != "active" {
            return Err(fault(Error::Conflict));
        }
        Ok(state)
    }
}

macro_rules! local_operation {
    ($request:ident, $response:ident) => {
        impl PeerRpcOperation<peer::$request> for Host {
            type Response = peer::$response;

            async fn execute(
                &self,
                owner: &TrustedPeerOwner,
                request: peer::$request,
            ) -> Result<Self::Response, ServiceFault> {
                // Private admission holds the write guard through the Work append.
                let _gate = self.preparation.read().await;
                self.local_application(owner).await?.execute(owner, request).await
            }
        }
    };
}

impl PeerRpcOperation<peer::EnrollRequest> for Host {
    type Response = peer::EnrollResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        mut request: peer::EnrollRequest,
    ) -> Result<Self::Response, ServiceFault> {
        // A new enrollment must never put the next directory read over its bound.
        let _gate = self.preparation.write().await;
        let binding = self.binding(owner).await.map_err(fault)?;
        if request.installation_id.as_deref() != Some(binding.identity.installation().as_str())
            || request.native_session_id.as_deref() != Some(binding.identity.native_session().as_str())
            || request.collaboration_ref.as_deref() != Some(binding.collaboration.as_str())
        {
            return Err(fault(Error::Denied));
        }
        let ids = self
            .store
            .enrolled(super::constants::PEER_LIMIT)
            .await
            .map_err(|_| fault(Error::Unavailable))?;
        if ids.len() == super::constants::PEER_LIMIT && !ids.contains(binding.identity.peer_id()) {
            return Err(fault(Error::HistoryLimit));
        }
        // The authenticated Session owns the display label for managed Agents.
        request.display_name = Some(binding.agent.clone());
        let policy = Directory(Vec::new()).policy(&binding).map_err(fault)?;
        self.application(policy).execute(owner, request).await
    }
}
local_operation!(HeartbeatRequest, HeartbeatResponse);

impl PeerRpcOperation<peer::DetachRequest> for Host {
    type Response = peer::DetachResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::DetachRequest,
    ) -> Result<Self::Response, ServiceFault> {
        if self.session_input_enabled() {
            // Serialize with AnswerSessionInput so a signed choice cannot land
            // after verified attachment loss but before withdrawal.
            let _gate = self.preparation.write().await;
            let reference = request.attachment_ref.clone();
            let response = self.local_application(owner).await?.execute(owner, request).await?;
            self.withdraw_detached_reviews(owner, reference.as_option().ok_or_else(|| fault(Error::InvalidInput))?)
                .await
                .map_err(fault)?;
            Ok(response)
        } else {
            let _gate = self.preparation.read().await;
            self.local_application(owner).await?.execute(owner, request).await
        }
    }
}

impl PeerRpcOperation<peer::RosterRequest> for Host {
    type Response = peer::RosterResponse;
    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::RosterRequest,
    ) -> Result<Self::Response, ServiceFault> {
        let _gate = self.preparation.read().await;
        let (_, _, application) = self.permit(owner).await?;
        application.execute(owner, request).await
    }
}
local_operation!(AcknowledgeBatchRequest, AcknowledgeBatchResponse);

impl PeerRpcOperation<peer::SendRequest> for Host {
    type Response = peer::SendResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::SendRequest,
    ) -> Result<Self::Response, ServiceFault> {
        if request.private_role.is_set() {
            return self.send_by_role(owner, request).await;
        }
        // Hold admission through the sender append. Take it before
        // preparation, in the same order as private role selection.
        let limits = self.coordination.as_ref().filter(|owner| owner.direct_limits);
        let _admission = match limits {
            Some(coordination) => Some(coordination.admission.lock().await),
            None => None,
        };
        let _gate = self.preparation.read().await;
        let (binding, directory, application) = self.permit(owner).await?;
        if request
            .idempotency_key
            .as_deref()
            .is_some_and(|key| key.starts_with(super::constants::REVIEW_PREFIX))
        {
            return Err(service_fault(Code::INVALID_ARGUMENT, "review requires a role"));
        }
        if request.queue_for_seconds.is_some() {
            return Err(service_fault(Code::INVALID_ARGUMENT, "queue requires a role"));
        }
        if let (Some(coordination), Some(id)) = (&self.coordination, request.idempotency_key.as_deref())
            && !id.starts_with("managed-reply-")
        {
            trogon_peer::IdempotencyKey::new(id)
                .map_err(|_| service_fault(Code::INVALID_ARGUMENT, "invalid request key"))?;
            if coordination
                .pending
                .get(&deferred::queue_key(self, &binding, id))
                .await
                .map_err(|_| fault(Error::Unavailable))?
                .is_some()
            {
                return Err(service_fault(Code::ABORTED, "assignment key conflict"));
            }
        }
        if let Some(id) = request
            .idempotency_key
            .as_deref()
            .and_then(|key| key.strip_prefix("managed-reply-"))
            && request.reply_to_message_id.as_deref() != Some(id)
        {
            return Err(fault(Error::Denied));
        }
        if let Some(parent) = request.reply_to_message_id.as_deref() {
            let member = directory
                .target(binding.identity.peer_id().as_str())
                .ok_or_else(|| fault(Error::Denied))?;
            let matching = member.history.state().inbox.iter().any(|entry| {
                entry.message.message_id.as_deref() == Some(parent)
                    && entry.message.sender_peer_id == request.recipient_peer_id
                    && entry.message.recipient_peer_id.as_deref() == Some(member.id().as_str())
                    && entry.disposition.batch_id.is_some()
            });
            if !matching || member.history.state().retirement(parent).is_some() {
                return Err(fault(Error::Denied));
            }
            self.active(&binding.team, parent).await?;
        }
        if let Some(coordination) = limits {
            self.admit_direct(coordination, owner, &request, &binding, &directory)
                .await?;
        }
        application.execute(owner, request).await
    }
}
