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
        Error::NotFound => (Code::NOT_FOUND, "managed reply has not been accepted"),
        Error::Conflict => (Code::FAILED_PRECONDITION, "handoff suspended"),
        _ => (Code::PERMISSION_DENIED, "managed peer operation denied"),
    };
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
        let directory = self.directory(Some(&binding.team)).await.map_err(fault)?;
        let policy = directory.policy(&binding).map_err(fault)?;
        Ok((binding, directory, self.application(policy)))
    }

    async fn active(&self, team: &str, id: &str) -> Result<(), ServiceFault> {
        let state = self
            .controls
            .read(&self.project.value, team, id)
            .await
            .map_err(|_| fault(Error::Unavailable))?;
        if state.status != "active" {
            return Err(fault(Error::Conflict));
        }
        Ok(())
    }
}

macro_rules! operation {
    ($request:ident, $response:ident) => {
        impl PeerRpcOperation<peer::$request> for Host {
            type Response = peer::$response;

            async fn execute(
                &self,
                owner: &TrustedPeerOwner,
                request: peer::$request,
            ) -> Result<Self::Response, ServiceFault> {
                let (_, _, application) = self.permit(owner).await?;
                application.execute(owner, request).await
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
operation!(HeartbeatRequest, HeartbeatResponse);
operation!(DetachRequest, DetachResponse);
operation!(RosterRequest, RosterResponse);
impl PeerRpcOperation<peer::StatusRequest> for Host {
    type Response = peer::StatusResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::StatusRequest,
    ) -> Result<Self::Response, ServiceFault> {
        use trogon_peer_service::PeerApplicationError;
        let (_, _, application) = self.permit(owner).await?;
        if !request
            .idempotency_key
            .as_deref()
            .is_some_and(|k| k.starts_with("managed-reply-"))
        {
            return application.execute(owner, request).await;
        }
        // Only a verified absence permits starting a turn. Keep the standard
        // Peer fault contract for ordinary status lookups.
        application
            .application()
            .status(owner, request)
            .await
            .map_err(|e| match e {
                PeerApplicationError::Evidence(trogon_peer::MessageError::MessageNotFound) => fault(Error::NotFound),
                PeerApplicationError::Denied(_) | PeerApplicationError::Scope => fault(Error::Denied),
                _ => fault(Error::Unavailable),
            })
    }
}
operation!(AcknowledgeBatchRequest, AcknowledgeBatchResponse);

impl PeerRpcOperation<peer::SendRequest> for Host {
    type Response = peer::SendResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::SendRequest,
    ) -> Result<Self::Response, ServiceFault> {
        let (binding, directory, application) = self.permit(owner).await?;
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
            if !matching {
                return Err(fault(Error::Denied));
            }
            self.active(&binding.team, parent).await?;
        }
        application.execute(owner, request).await
    }
}

impl PeerRpcOperation<peer::PrepareBatchRequest> for Host {
    type Response = peer::PrepareBatchResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::PrepareBatchRequest,
    ) -> Result<Self::Response, ServiceFault> {
        let _gate = self.preparation.read().await;
        let (binding, directory, application) = self.permit(owner).await?;
        let member = directory
            .target(binding.identity.peer_id().as_str())
            .filter(|m| m.binding == binding)
            .ok_or_else(|| fault(Error::Denied))?;
        // A pause after intake must not create an undisplayable prepared batch.
        // Preserve FIFO until the operator resumes or cancellation is settled.
        let replay = member
            .history
            .state()
            .batches
            .iter()
            .any(|b| !b.acknowledged_at.is_set());
        if !replay {
            let now = chrono::Utc::now();
            for record in member
                .history
                .inbox()
                .filter(|r| !r.entry().disposition.is_set() && r.expires_at() > now)
                .take(1)
            {
                let sender = record
                    .metadata()
                    .sender_peer_id
                    .as_deref()
                    .and_then(|id| directory.target(id))
                    .ok_or_else(|| fault(Error::Denied))?;
                if sender.binding.collaboration != binding.collaboration {
                    return Err(fault(Error::Denied));
                }
                let control = self
                    .controls
                    .read(&self.project.value, &binding.team, record.message_id().as_str())
                    .await
                    .map_err(|_| fault(Error::Unavailable))?;
                if control.status != "active" {
                    if request.attachment_ref != member.history.state().attachment.attachment_ref {
                        return Err(fault(Error::Denied));
                    }
                    return Ok(peer::PrepareBatchResponse {
                        content_availability: Some(
                            peer::ContentAvailability::CONTENT_AVAILABILITY_RETRY_UNAVAILABLE.into(),
                        ),
                        ..Default::default()
                    });
                }
            }
        }
        let reply = application.execute(owner, request).await?;
        if !reply.messages.is_empty() {
            // A cached presentation may have been prepared before revocation or a pause.
            let current = self.directory(Some(&binding.team)).await.map_err(fault)?;
            if current.target(binding.identity.peer_id().as_str()).map(|m| &m.binding) != Some(&binding) {
                return Err(fault(Error::Denied));
            }
            for message in &reply.messages {
                let sender = message
                    .metadata
                    .sender_peer_id
                    .as_deref()
                    .ok_or_else(|| fault(Error::InvalidHistory))?;
                let id = message
                    .metadata
                    .message_id
                    .as_deref()
                    .ok_or_else(|| fault(Error::InvalidHistory))?;
                if !current
                    .target(sender)
                    .is_some_and(|m| m.binding.collaboration == binding.collaboration)
                {
                    return Err(fault(Error::Denied));
                }
                self.active(&binding.team, id).await?;
            }
        }
        Ok(reply)
    }
}
