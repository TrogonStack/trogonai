use crate::constants::{CONFLICT_RETRY_LIMIT, PEER_REPLAY_LIMIT};
use crate::scoped_peer_store::ScopedPeerStore;
use crate::{
    attachment_input::attachment, peer_application_error::PeerApplicationError, peer_clock::PeerClock,
    peer_service::PeerService,
};
use trogon_decider_runtime::{
    AdmissionError, CommandAuthorizer, CommandError, CommandPrincipal, DeciderRuntime, DecisionError, Native,
    PrincipalId, PrincipalKind, StoreError, StreamAppend, StreamRead,
};
use trogon_peer::{Detach, DetachError, Heartbeat, HeartbeatError, PeerId, PeerObservation, TrustedPeerOwner};
use trogonai_base_proto::convert::datetime_from_timestamp;
use trogonai_peers_proto::{state_v1alpha1, v1alpha1 as proto};
impl<S, P, C> PeerService<S, P, C>
where
    S: StreamRead<PeerId> + StreamAppend<PeerId> + ScopedPeerStore,
    P: CommandAuthorizer<Heartbeat> + CommandAuthorizer<Detach> + Send + Sync,
    C: PeerClock,
{
    pub async fn heartbeat(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::HeartbeatRequest,
    ) -> Result<
        proto::HeartbeatResponse,
        PeerApplicationError<<S as StreamRead<PeerId>>::Error, <S as StreamAppend<PeerId>>::Error>,
    > {
        if self.store.tenant() != owner.tenant() {
            return Err(PeerApplicationError::Scope);
        }
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let availability = request
            .availability
            .and_then(|v| v.as_known())
            .ok_or(PeerApplicationError::Input)?;
        let condition = request
            .condition
            .map(|v| v.as_known().ok_or(PeerApplicationError::Input))
            .transpose()?;
        let active = request
            .active_at
            .as_option()
            .map(|at| datetime_from_timestamp(at).map_err(|_| PeerApplicationError::Input))
            .transpose()?;
        let observation = PeerObservation::new(availability, condition, active)?;
        let principal = CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new(owner.caller().as_str())?);
        let mut retries_left = CONFLICT_RETRY_LIMIT.as_u32();
        let runtime = DeciderRuntime::new(&self.store, Native)
            .with_authorizer(&self.authorizer)
            .with_replay_limit(PEER_REPLAY_LIMIT);
        let mut validated_position = None;
        let result = loop {
            let command = Heartbeat::new(owner.clone(), reference.clone(), observation.clone(), self.clock.now())?;
            self.authorizer
                .authorize_execution(Some(&principal), &command)
                .map_err(|error| {
                    PeerApplicationError::Heartbeat(CommandError::Admission(AdmissionError::Unauthorized(error)))
                })?;
            let position = match validated_position.take() {
                Some(position) => position,
                None => {
                    crate::history::load_with_position(&self.store, reference.peer_id())
                        .await
                        .map_err(PeerApplicationError::LifetimeHistory)?
                        .1
                }
            };
            let command = Heartbeat::new(owner.clone(), reference.clone(), observation.clone(), self.clock.now())?;
            let result = runtime
                .execute(&command)
                .with_expected_revision(position)
                .with_principal(principal.clone())
                .await;
            if retries_left > 0
                && matches!(
                    &result,
                    Err(CommandError::Decision(DecisionError::Rejected(
                        HeartbeatError::ClockRegression
                    )))
                )
            {
                let (_, current_position) = crate::history::load_with_position(&self.store, reference.peer_id())
                    .await
                    .map_err(PeerApplicationError::LifetimeHistory)?;
                if current_position > position {
                    validated_position = Some(current_position);
                    retries_left -= 1;
                    continue;
                }
            }
            if retries_left > 0
                && matches!(&result, Err(CommandError::Store(StoreError::Append(error)))
                if self.store.classify_append_failure(error) == trogon_decider_runtime::AppendFailure::WriteConflict)
            {
                retries_left -= 1;
                continue;
            }
            break result.map_err(|error| PeerApplicationError::Heartbeat(error.without_terminal_state()))?;
        };
        Ok(proto::HeartbeatResponse {
            attachment: state_v1alpha1::PeerState::from(result.state).attachment,
        })
    }
    pub async fn detach(
        &self,
        owner: &TrustedPeerOwner,
        request: proto::DetachRequest,
    ) -> Result<
        proto::DetachResponse,
        PeerApplicationError<<S as StreamRead<PeerId>>::Error, <S as StreamAppend<PeerId>>::Error>,
    > {
        if self.store.tenant() != owner.tenant() {
            return Err(PeerApplicationError::Scope);
        }
        let reference = attachment(request.attachment_ref.as_option().ok_or(PeerApplicationError::Input)?)?;
        let principal = CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new(owner.caller().as_str())?);
        let mut retries_left = CONFLICT_RETRY_LIMIT.as_u32();
        let runtime = DeciderRuntime::new(&self.store, Native)
            .with_authorizer(&self.authorizer)
            .with_replay_limit(PEER_REPLAY_LIMIT);
        let mut validated_position = None;
        let result = loop {
            let command = Detach::new(owner.clone(), reference.clone(), self.clock.now())?;
            self.authorizer
                .authorize_execution(Some(&principal), &command)
                .map_err(|error| {
                    PeerApplicationError::Detach(CommandError::Admission(AdmissionError::Unauthorized(error)))
                })?;
            let position = match validated_position.take() {
                Some(position) => position,
                None => {
                    crate::history::load_with_position(&self.store, reference.peer_id())
                        .await
                        .map_err(PeerApplicationError::LifetimeHistory)?
                        .1
                }
            };
            let command = Detach::new(owner.clone(), reference.clone(), self.clock.now())?;
            let result = runtime
                .execute(&command)
                .with_expected_revision(position)
                .with_principal(principal.clone())
                .await;
            if retries_left > 0
                && matches!(
                    &result,
                    Err(CommandError::Decision(DecisionError::Rejected(
                        DetachError::ClockRegression
                    )))
                )
            {
                let (_, current_position) = crate::history::load_with_position(&self.store, reference.peer_id())
                    .await
                    .map_err(PeerApplicationError::LifetimeHistory)?;
                if current_position > position {
                    validated_position = Some(current_position);
                    retries_left -= 1;
                    continue;
                }
            }
            if retries_left > 0
                && matches!(&result, Err(CommandError::Store(StoreError::Append(error)))
                if self.store.classify_append_failure(error) == trogon_decider_runtime::AppendFailure::WriteConflict)
            {
                retries_left -= 1;
                continue;
            }
            break result;
        };
        match result {
            Ok(_) => Ok(proto::DetachResponse {}),
            Err(CommandError::Decision(DecisionError::Rejected(DetachError::AlreadyDetached))) => {
                crate::history::load(&self.store, reference.peer_id())
                    .await
                    .map_err(PeerApplicationError::LifetimeHistory)?;
                Ok(proto::DetachResponse {})
            }
            Err(error) => Err(PeerApplicationError::Detach(error.without_terminal_state())),
        }
    }
}
