use trogon_decider_runtime::{
    CommandError, CommandExecution, Decider as _, DecisionError, Evolve, ReadFrom, ReadStreamRequest, StreamPosition,
    StreamRead,
};
use trogonai_connections_proto::control::v1alpha1::ControlRequestRecord;

use super::lifecycle::{
    AcceptReservation, ImportLegacyReservation, LifecycleError, LifecycleEvent, LifecycleState, ReservationSnapshot,
    ReservationTransition, UpdateReservation,
};
use super::{
    ReservationClaim, ReservationEntry, ReservationProof, ReservationRecord, ReservationState, StaticReservationKey,
    StaticReservationStore, StaticReservationStoreError,
};

#[derive(Clone)]
pub struct StaticReservationLedger<S> {
    store: S,
}

impl<S: StaticReservationStore> StaticReservationLedger<S> {
    pub const fn new(store: S) -> Self {
        Self { store }
    }

    pub(in super::super) async fn prepare_proof(
        &self,
        key: &StaticReservationKey,
        proposed: ReservationProof,
    ) -> Result<ReservationProof, StaticReservationStoreError> {
        let key = key.storage_key();
        if let Some(bytes) = self.store.load(&key).await? {
            return ReservationProof::decode(&bytes);
        }
        let history = self
            .store
            .history()
            .read_stream(ReadStreamRequest {
                stream_id: &key,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        if history.current_position.is_some() {
            // A restore must recover the original proof. A new submission cannot replace it.
            let bytes = self
                .store
                .load(&key)
                .await?
                .ok_or(StaticReservationStoreError::Unavailable)?;
            return ReservationProof::decode(&bytes);
        }
        self.store.create(&key, proposed.encode()?).await?;
        let bytes = self
            .store
            .load(&key)
            .await?
            .ok_or(StaticReservationStoreError::Unavailable)?;
        ReservationProof::decode(&bytes)
    }

    pub(in super::super) async fn reserve(
        &self,
        key: &StaticReservationKey,
        proof: &ReservationProof,
        receipt: ControlRequestRecord,
    ) -> Result<ReservationEntry, StaticReservationStoreError> {
        let stream_id = key.storage_key();
        if let Some(entry) = self.load(&stream_id, &proof.reservation).await? {
            return Ok(entry);
        }
        let candidate = proof
            .reservation
            .candidate
            .as_option()
            .cloned()
            .ok_or(StaticReservationStoreError::Codec)?;
        let history = self.store.history();
        let executed = if let Some((receipt, state)) = &proof.legacy {
            let command = ImportLegacyReservation::new(
                stream_id.clone(),
                ReservationSnapshot {
                    candidate,
                    receipt: receipt.clone(),
                    state: state.clone(),
                },
            )
            .map_err(|_| StaticReservationStoreError::Codec)?;
            CommandExecution::new(history, &command).execute().await
        } else {
            let command = AcceptReservation::new(
                stream_id.clone(),
                ReservationSnapshot {
                    candidate,
                    receipt,
                    state: ReservationState::Accepted,
                },
            )
            .map_err(|_| StaticReservationStoreError::Codec)?;
            CommandExecution::new(history, &command).execute().await
        };
        match executed {
            Ok(result) => entry_from_state(&proof.reservation, &result.state, Some(result.stream_position))?
                .ok_or(StaticReservationStoreError::Codec),
            // A concurrent acceptance or a lost acknowledgement is usable only after replay.
            Err(_) => self
                .load(&stream_id, &proof.reservation)
                .await?
                .ok_or(StaticReservationStoreError::Unavailable),
        }
    }

    pub(in super::super) async fn claim(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        now_seconds: i64,
        lease_seconds: i64,
    ) -> Result<ReservationClaim, StaticReservationStoreError> {
        let command = UpdateReservation::new(
            key.storage_key(),
            ReservationTransition::Claim {
                owner: owner.to_vec(),
                now_seconds,
                expires_at: now_seconds.saturating_add(lease_seconds),
            },
        )
        .map_err(|_| StaticReservationStoreError::Codec)?;
        match CommandExecution::new(self.store.history(), &command)
            .with_expected_revision(entry.revision)
            .execute()
            .await
        {
            Ok(result) => {
                let claimed = entry_from_state(&entry.record.reservation, &result.state, Some(result.stream_position))?
                    .ok_or(StaticReservationStoreError::Codec)?;
                Ok(ReservationClaim::Claimed(Box::new(claimed)))
            }
            Err(error) => {
                let current = self
                    .load(command.stream_id(), &entry.record.reservation)
                    .await?
                    .ok_or(StaticReservationStoreError::Unavailable)?;
                if current.revision != entry.revision
                    || matches!(
                        error,
                        CommandError::Decision(
                            DecisionError::Terminal { .. } | DecisionError::Rejected(LifecycleError::Busy)
                        )
                    )
                {
                    Ok(ReservationClaim::NotClaimed(Box::new(current)))
                } else {
                    Err(StaticReservationStoreError::Unavailable)
                }
            }
        }
    }

    pub(in super::super) async fn release(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        receipt: ControlRequestRecord,
    ) -> Result<(), StaticReservationStoreError> {
        self.update(
            key,
            entry,
            ReservationTransition::Release {
                owner: owner.to_vec(),
                receipt,
            },
        )
        .await
    }

    pub(in super::super) async fn settle(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        receipt: ControlRequestRecord,
    ) -> Result<(), StaticReservationStoreError> {
        self.update(
            key,
            entry,
            ReservationTransition::Settle {
                owner: owner.to_vec(),
                receipt,
            },
        )
        .await
    }

    async fn update(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        transition: ReservationTransition,
    ) -> Result<(), StaticReservationStoreError> {
        let command =
            UpdateReservation::new(key.storage_key(), transition).map_err(|_| StaticReservationStoreError::Codec)?;
        CommandExecution::new(self.store.history(), &command)
            .with_expected_revision(entry.revision)
            .execute()
            .await
            .map(|_| ())
            .map_err(|_| StaticReservationStoreError::Unavailable)
    }

    async fn load(
        &self,
        stream_id: &str,
        reservation: &trogonai_credential_broker_proto::material::v1alpha1::StaticCandidateReservation,
    ) -> Result<Option<ReservationEntry>, StaticReservationStoreError> {
        let result = self
            .store
            .history()
            .read_stream(ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        let mut state = LifecycleState::default();
        for event in &result.events {
            let Some(event) = event
                .decode::<LifecycleEvent>()
                .map_err(|_| StaticReservationStoreError::Codec)?
            else {
                return Err(StaticReservationStoreError::Codec);
            };
            state = state.evolve(&event).map_err(|_| StaticReservationStoreError::Codec)?;
        }
        entry_from_state(reservation, &state, result.current_position)
    }
}

fn entry_from_state(
    reservation: &trogonai_credential_broker_proto::material::v1alpha1::StaticCandidateReservation,
    state: &LifecycleState,
    revision: Option<StreamPosition>,
) -> Result<Option<ReservationEntry>, StaticReservationStoreError> {
    match (state.present(), revision) {
        (None, None) => Ok(None),
        (Some(snapshot), Some(revision)) if reservation.candidate.as_option() == Some(&snapshot.candidate) => {
            Ok(Some(ReservationEntry {
                revision,
                record: ReservationRecord {
                    reservation: reservation.clone(),
                    receipt: snapshot.receipt.clone(),
                    state: snapshot.state.clone(),
                },
            }))
        }
        _ => Err(StaticReservationStoreError::Codec),
    }
}
