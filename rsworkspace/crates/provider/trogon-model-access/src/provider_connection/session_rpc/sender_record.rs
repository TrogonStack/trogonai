//! Persist the request identity before the enrolled sender can send. This
//! record can locate a reply, but only a completed Session turn can confirm it.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::StreamPosition;
use trogon_peer_nats::PeerRequesterConfig;
use trogon_team_nats::{ExclusiveSessionRevisions, TrustedTeamSessionRuntime, VerifiedBrokerAccount};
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

/// Strict owned wrapper. Pins exclusive assignment inside the nested v1 record
/// and the binding revision beside it. Preissued recall rejects this shape.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedRecord {
    version: u8,
    binding: NonZeroU64,
    record: Record,
}

impl OwnedRecord {
    fn parse(bytes: &[u8]) -> Result<Self, TrustedPeerRunError> {
        let owned: Self = serde_json::from_slice(bytes).map_err(|_| TrustedPeerRunError::Assignment)?;
        if owned.version != 2 || owned.record.version != 1 {
            return Err(TrustedPeerRunError::Assignment);
        }
        Ok(owned)
    }
}

fn record_v1(
    access: &ApprovedPrimaryAccess,
    inventory: NonZeroU64,
    revision: StreamPosition,
    turn: Uuid,
    request: &DirectRecovery,
) -> Record {
    Record {
        version: 1,
        reader: access.reader.to_string(),
        plan: access.plan_digest,
        inventory,
        revision,
        turn: *turn.as_bytes(),
        reviewer: request.reviewer().as_str().to_owned(),
        request: request.request_key().to_owned(),
        size: request.content_size_bytes(),
    }
}

fn matched_turn(record: &Record, access: &ApprovedPrimaryAccess) -> Result<Uuid, TrustedPeerRunError> {
    let turn_id = Uuid::from_bytes(record.turn);
    if record.version != 1
        || record.reader != access.reader.to_string()
        || record.plan != access.plan_digest
        || turn_id.is_nil()
    {
        return Err(TrustedPeerRunError::Assignment);
    }
    Ok(turn_id)
}

fn restore(
    record: Record,
    turn_id: Uuid,
    connection: SenderReconnect,
) -> Result<(PreissuedSenderRecovery, DirectRecovery), TrustedPeerRunError> {
    let request = DirectRecovery::for_session(&connection.reviewer, &record.request, record.size)?;
    if request.reviewer().as_str() != record.reviewer {
        return Err(TrustedPeerRunError::Assignment);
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
        let record = record_v1(access, inventory, revision, turn, request);
        self.stage_sealed(access, &record).await
    }

    /// Retain exclusive assignment and binding revisions for owned recovery.
    /// Never writes the preissued v1 shape.
    pub(in crate::provider_connection) async fn remember_owned(
        &self,
        access: &ApprovedPrimaryAccess,
        revisions: ExclusiveSessionRevisions,
        revision: StreamPosition,
        turn: Uuid,
        request: &DirectRecovery,
    ) -> Result<(), TrustedPeerRunError> {
        if !self.belongs_to(&access.tenant) || turn.is_nil() {
            return Err(TrustedPeerRunError::Assignment);
        }
        let ExclusiveSessionRevisions { assignment, binding } = revisions;
        let owned = OwnedRecord {
            version: 2,
            binding,
            record: record_v1(access, assignment, revision, turn, request),
        };
        self.stage_sealed(access, &owned).await
    }

    pub(super) async fn recall(
        &self,
        access: &ApprovedPrimaryAccess,
        connection: SenderReconnect,
    ) -> Result<(PreissuedSenderRecovery, DirectRecovery), TrustedPeerRunError> {
        let bytes = self.open_sealed(access, &connection).await?;
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| TrustedPeerRunError::Assignment)?;
        let turn_id = matched_turn(&record, access)?;
        restore(record, turn_id, connection)
    }

    /// Reopen an owned exclusive record. Rejects preissued v1 bytes.
    /// Returns the original exclusive assignment on
    /// [`PreissuedSenderRecovery::assignment_revision`] and the binding revision.
    pub(super) async fn recall_owned(
        &self,
        access: &ApprovedPrimaryAccess,
        connection: SenderReconnect,
    ) -> Result<(PreissuedSenderRecovery, DirectRecovery, NonZeroU64), TrustedPeerRunError> {
        let bytes = self.open_sealed(access, &connection).await?;
        let owned = OwnedRecord::parse(&bytes)?;
        let binding = owned.binding;
        let turn_id = matched_turn(&owned.record, access)?;
        let (recovery, request) = restore(owned.record, turn_id, connection)?;
        Ok((recovery, request, binding))
    }

    async fn stage_sealed<T: Serialize>(
        &self,
        access: &ApprovedPrimaryAccess,
        value: &T,
    ) -> Result<(), TrustedPeerRunError> {
        let bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|_| TrustedPeerRunError::Assignment)?);
        self.stage(&access.key, &access.attempt, &bytes)
            .await
            .map_err(|_| TrustedPeerRunError::Assignment)
    }

    async fn open_sealed(
        &self,
        access: &ApprovedPrimaryAccess,
        connection: &SenderReconnect,
    ) -> Result<Zeroizing<Vec<u8>>, TrustedPeerRunError> {
        if !self.belongs_to(&access.tenant) || connection.broker.as_str() != access.tenant.as_str() {
            return Err(TrustedPeerRunError::Assignment);
        }
        self.read(&access.key, &access.attempt)
            .await
            .map_err(|_| TrustedPeerRunError::Assignment)?
            .ok_or(TrustedPeerRunError::Assignment)
    }
}

#[cfg(test)]
mod tests {
    use super::{OwnedRecord, Record};
    use std::num::NonZeroU64;
    use trogon_decider_runtime::StreamPosition;
    use uuid::Uuid;

    fn sample_record(inventory: u64) -> Record {
        Record {
            version: 1,
            reader: "reader".into(),
            plan: [9; 32],
            inventory: NonZeroU64::new(inventory).unwrap(),
            revision: StreamPosition::new(NonZeroU64::new(3).unwrap()),
            turn: *Uuid::from_u128(7).as_bytes(),
            reviewer: "reviewer".into(),
            request: "review-installed".into(),
            size: 4,
        }
    }

    fn sample_owned(assignment: u64, binding: u64) -> OwnedRecord {
        OwnedRecord {
            version: 2,
            binding: NonZeroU64::new(binding).unwrap(),
            record: sample_record(assignment),
        }
    }

    #[test]
    fn v1_roundtrip_keeps_preissued_wire_shape() {
        let record = sample_record(11);
        let bytes = serde_json::to_vec(&record).unwrap();
        let parsed: Record = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.inventory.get(), 11);
        assert_eq!(parsed.revision.as_u64(), 3);
        assert!(serde_json::from_slice::<OwnedRecord>(&bytes).is_err());
    }

    #[test]
    fn v2_roundtrip_pins_assignment_and_binding() {
        let owned = sample_owned(11, 17);
        let bytes = serde_json::to_vec(&owned).unwrap();
        let parsed = OwnedRecord::parse(&bytes).unwrap();
        assert_eq!(parsed.version, 2);
        assert_eq!(parsed.binding.get(), 17);
        assert_eq!(parsed.record.version, 1);
        assert_eq!(parsed.record.inventory.get(), 11);
        assert!(serde_json::from_slice::<Record>(&bytes).is_err());
    }

    #[test]
    fn exclusive_recall_rejects_changed_versions_extra_fields_and_zero_pins() {
        let original = serde_json::to_value(sample_owned(5, 9)).unwrap();
        for (path, value) in [
            ("/version", 1),
            ("/record/version", 2),
            ("/binding", 0),
            ("/record/inventory", 0),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(path).unwrap() = value.into();
            assert!(OwnedRecord::parse(&serde_json::to_vec(&changed).unwrap()).is_err());
        }
        for path in ["", "/record"] {
            let mut changed = original.clone();
            changed.pointer_mut(path).unwrap()["extra"] = 1.into();
            assert!(OwnedRecord::parse(&serde_json::to_vec(&changed).unwrap()).is_err());
        }
    }
}
