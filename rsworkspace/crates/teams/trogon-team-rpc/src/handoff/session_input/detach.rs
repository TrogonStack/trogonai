//! Close pending review choices after an authenticated Detach commits.

use std::num::NonZeroU64;

use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_peer::TrustedPeerOwner;
use trogon_team::input::{InputPhase, WithdrawSessionInput};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::peers::v1alpha1::{AttachmentRef, AttachmentStatus};

use super::{Host, Proof, now};

impl Host {
    // The preparation write lock spans Detach and this call. A retry can
    // finish the withdrawal if the host lost its reply after either append.
    pub(in crate::handoff) async fn withdraw_detached_reviews(
        &self,
        owner: &TrustedPeerOwner,
        lost: &AttachmentRef,
    ) -> Result<(), Error> {
        let Some(inputs) = &self.inputs else { return Ok(()) };
        let binding = self.binding(owner).await?;
        let history = self
            .store
            .history(binding.identity.peer_id())
            .await
            .map_err(|_| Error::Unavailable)?;
        let state = history.state();
        if state.attachment.attachment_ref.as_option() != Some(lost)
            || state.attachment.status.and_then(|s| s.as_known()) != Some(AttachmentStatus::ATTACHMENT_STATUS_DETACHED)
        {
            return Ok(());
        }
        let proof = Proof::new(lost.peer_id.clone(), lost.connector_id.clone(), lost.generation)?;
        for batch in state.batches.iter().filter(|batch| state.batch_pending(batch)) {
            let [id] = batch.message_ids.as_slice() else { continue };
            if !state.turn_reservations.iter().any(|reservation| {
                reservation.batch_id == batch.batch_id && reservation.attachment_ref.as_option() == Some(lost)
            }) {
                continue;
            }
            let stream = match self.detached_input(&binding.team, id, owner, &proof).await {
                Ok(stream) => stream,
                Err(Error::Denied | Error::NotFound) => continue,
                Err(error) => return Err(error),
            };
            let current = inputs.history.read(&stream).await?;
            if !matches!(current.phase(), InputPhase::Pending { .. }) {
                continue;
            }
            let scope = stream.scope();
            let actor = CommandPrincipal::new(
                PrincipalKind::Agent,
                PrincipalId::new(scope.agent_id.as_str()).map_err(|_| Error::InvalidHistory)?,
            );
            let command = WithdrawSessionInput::new(
                stream.clone(),
                current
                    .revision()
                    .and_then(NonZeroU64::new)
                    .ok_or(Error::InvalidHistory)?,
                scope.caller_id.clone(),
                scope.attachment_id.clone(),
                now()?,
            );
            inputs.history.withdraw(&command, &actor).await?;
        }
        Ok(())
    }
}
