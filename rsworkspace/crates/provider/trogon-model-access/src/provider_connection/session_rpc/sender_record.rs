//! Persist the request identity before the enrolled sender can send. This
//! record can locate a reply, but only a completed Session turn can confirm it.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::StreamPosition;
use trogon_peer_nats::PeerRequesterConfig;
use trogon_team_nats::{TrustedTeamSessionRuntime, VerifiedBrokerAccount};
use trogon_team_rpc::{DirectRecovery, TrustedPeerRunError};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::super::validation::session::{ApprovedPrimaryAccess, SenderRecoveryJournal};
/// Coordinates retained by the authenticated sender owner before dispatch.
/// Use the original assignment revision, connection revision and turn ID.
/// The Peer connection needs no ACP responder or Session input grants.
pub struct PreissuedSenderRecovery {
    pub broker: VerifiedBrokerAccount,
    pub peer: PeerRequesterConfig,
    pub client: async_nats::Client,
    pub acp_prefix: String,
    pub assignment_revision: u64,
    pub revision: StreamPosition,
    pub turn_id: Uuid,
}

/// Fresh restricted connection and independently resolved reviewer. No request
/// key, turn ID, assignment text or revision comes from the replacement worker.
pub struct SenderReconnect {
    pub broker: VerifiedBrokerAccount,
    pub peer: PeerRequesterConfig,
    pub client: async_nats::Client,
    pub acp_prefix: String,
    pub reviewer: TrustedTeamSessionRuntime,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    reader: String,
    plan: [u8; 32],
    inventory: NonZeroU64,
    revision: StreamPosition,
    turn: [u8; 16],
    reviewer: String,
    request: String,
    size: usize,
}

impl SenderRecoveryJournal {
    pub(in crate::provider_connection) async fn remember(
        &self,
        access: &ApprovedPrimaryAccess,
        inventory: NonZeroU64,
        revision: StreamPosition,
        turn: Uuid,
        request: &DirectRecovery,
    ) -> Result<(), TrustedPeerRunError> {
        if !self.belongs_to(&access.tenant) || turn.is_nil() {
            return Err(TrustedPeerRunError::Assignment);
        }
        let record = Record {
            version: 1,
            reader: access.reader.to_string(),
            plan: access.plan_digest,
            inventory,
            revision,
            turn: *turn.as_bytes(),
            reviewer: request.reviewer().as_str().to_owned(),
            request: request.request_key().to_owned(),
            size: request.content_size_bytes(),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&record).map_err(|_| TrustedPeerRunError::Assignment)?);
        self.stage(&access.key, &access.attempt, &bytes)
            .await
            .map_err(|_| TrustedPeerRunError::Assignment)
    }

    pub(super) async fn recall(
        &self,
        access: &ApprovedPrimaryAccess,
        connection: SenderReconnect,
    ) -> Result<(PreissuedSenderRecovery, DirectRecovery), TrustedPeerRunError> {
        let invalid = TrustedPeerRunError::Assignment;
        if !self.belongs_to(&access.tenant) || connection.broker.as_str() != access.tenant.as_str() {
            return Err(invalid);
        }
        let bytes = self
            .read(&access.key, &access.attempt)
            .await
            .map_err(|_| TrustedPeerRunError::Assignment)?
            .ok_or(TrustedPeerRunError::Assignment)?;
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| TrustedPeerRunError::Assignment)?;
        let turn_id = Uuid::from_bytes(record.turn);
        if record.version != 1
            || record.reader != access.reader.to_string()
            || record.plan != access.plan_digest
            || turn_id.is_nil()
        {
            return Err(invalid);
        }
        let request = DirectRecovery::for_session(&connection.reviewer, &record.request, record.size)?;
        if request.reviewer().as_str() != record.reviewer {
            return Err(invalid);
        }
        Ok((
            PreissuedSenderRecovery {
                broker: connection.broker,
                peer: connection.peer,
                client: connection.client,
                acp_prefix: connection.acp_prefix,
                assignment_revision: record.inventory.get(),
                revision: record.revision,
                turn_id,
            },
            request,
        ))
    }
}
