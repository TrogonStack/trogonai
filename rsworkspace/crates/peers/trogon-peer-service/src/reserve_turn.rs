use crate::{
    attachment_input::attachment,
    peer_access::PeerAccess,
    peer_application::{ApplicationResult, PeerApplication},
    peer_application_error::PeerApplicationError,
    peer_clock::PeerClock,
    peer_operation::PeerOperation,
    scoped_peer_store::ScopedPeerStore,
};
use trogon_decider_runtime::{CommandAuthorizer, StreamAppend, StreamRead};
use trogon_peer::{MessageId, PeerId, ReserveTurn, TrustedPeerOwner};
use trogonai_proto::peers::v1alpha1 as proto;

impl<S, P, C, Content, Cache, Ids, Catalog> PeerApplication<S, P, C, Content, Cache, Ids, Catalog>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<PeerAccess> + CommandAuthorizer<ReserveTurn> + Send + Sync,
    C: PeerClock,
{
    pub async fn reserve_turn(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::PrepareBatchRequest,
    ) -> ApplicationResult<proto::PrepareBatchResponse, S> {
        self.reserve_turn_inner(owner, request, None).await
    }

    pub async fn reserve_turn_for_attempt(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::PrepareBatchRequest,
        attempt: u32,
    ) -> ApplicationResult<proto::PrepareBatchResponse, S> {
        self.reserve_turn_inner(owner, request, Some(attempt)).await
    }

    async fn reserve_turn_inner(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::PrepareBatchRequest,
        attempt: Option<u32>,
    ) -> ApplicationResult<proto::PrepareBatchResponse, S> {
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let message_id = MessageId::new(
            request
                .reserve_turn_for
                .filter(|value| !value.is_empty())
                .ok_or(PeerApplicationError::Input)?,
        )?;
        if request.prompt_id.is_some() || request.expected_request_id.is_some() {
            return Err(PeerApplicationError::Input);
        }
        self.authorize(owner, reference.peer_id(), PeerOperation::Prepare)?;
        let state = self
            .execute_message_with_builder(owner, self.clock.now(), |now| {
                let command = ReserveTurn::new(owner.clone(), reference.clone(), message_id.clone(), now);
                Ok(match attempt {
                    Some(attempt) => command.for_attempt(attempt),
                    None => command,
                })
            })
            .await?;
        Ok(proto::PrepareBatchResponse {
            batch: Default::default(),
            messages: Vec::new(),
            content_availability: None,
            reserved_turn_attempt: Some(state.turn_attempts(message_id.as_str())),
        })
    }
}
