use super::{Code, Error, Host, PeerRpcOperation, ServiceFault, TrustedPeerOwner, fault, peer, service_fault};
use trogon_peer_service::PeerApplicationError;

impl PeerRpcOperation<peer::StatusRequest> for Host {
    type Response = peer::StatusResponse;

    async fn execute(
        &self,
        owner: &TrustedPeerOwner,
        request: peer::StatusRequest,
    ) -> Result<Self::Response, ServiceFault> {
        let _gate = self.preparation.read().await;
        let (binding, directory, application) = self.permit(owner).await?;
        let Some(parent) = request
            .idempotency_key
            .as_deref()
            .and_then(|k| k.strip_prefix("managed-reply-"))
        else {
            return application.execute(owner, request).await;
        };
        // A missing reply is permission to start work only while the original
        // sender is still a member and its assignment has been prepared.
        let sender = directory
            .target(binding.identity.peer_id().as_str())
            .filter(|member| member.binding == binding)
            .and_then(|member| {
                member.history.state().inbox.iter().find(|entry| {
                    entry.message.message_id.as_deref() == Some(parent)
                        && entry.message.reply_to_message_id.is_none()
                        && entry.disposition.batch_id.is_some()
                })
            })
            .and_then(|entry| entry.message.sender_peer_id.as_deref())
            .and_then(|id| directory.target(id))
            .ok_or_else(|| fault(Error::Denied))?;
        if sender.binding.collaboration != binding.collaboration {
            return Err(fault(Error::Denied));
        }
        self.active(&binding.team, parent).await?;
        // Only a verified absence permits starting a turn. Keep the standard
        // Peer fault contract for ordinary status lookups.
        application
            .application()
            .status(owner, request)
            .await
            .map_err(|e| match e {
                PeerApplicationError::Evidence(trogon_peer::MessageError::MessageNotFound) => {
                    service_fault(Code::NOT_FOUND, "managed reply has not been accepted")
                }
                PeerApplicationError::Denied(_) | PeerApplicationError::Scope => fault(Error::Denied),
                _ => fault(Error::Unavailable),
            })
    }
}
