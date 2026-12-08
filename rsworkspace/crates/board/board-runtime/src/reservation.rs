//! Cross-subject uniqueness through decider-owned reservation subjects.
//!
//! A Thread subject can only decide about itself, so "one external connector location has one
//! native root" and "one message id lives in one thread" cannot be enforced by a Thread append.
//! Each such key owns one reservation subject (`trogonai.board.v1.events.{board}.reservation.res-*`)
//! decided by [`ReservationCommand`]. The first owner to append `Reserved` wins; every later
//! claimant reads that decision through the shared decider runtime.
//!
//! Write order is reserve first, then append the Thread event. A crash between the two leaves the
//! reservation without its Thread event. Nothing is rolled back: the same owner retrying re-reserves
//! idempotently and finishes the append, and any other owner is correctly refused, because the
//! key now belongs to the first one.
//!
//! Backfill: history written before reservations existed has no reservation events. On a
//! reservation miss the rebuildable lookup index is consulted once, and what it holds is converted
//! into a reservation for the owner it names before the caller's own claim is decided. After that
//! the reservation subject is the authority and the index is never consulted for that key again.

use std::future::Future;

use anyhow::{Result, anyhow, ensure};
use board_domain::{
    reservation::{ReservationCommand, ReservationError, ReservationState},
    thread::ThreadError,
};
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{CommandExecution, Headers};
use trogonai_proto::board::reservations::v1::ReservationEvent;

use crate::{Family, Store, lookup::Lookups, thread_revision::is_revision_conflict};

mod constants;
mod transfer;

/// Outcome of a reservation claim.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reserved {
    /// The caller owns the key, newly or because it already did.
    Held,
    /// Another owner holds the key.
    Taken { owner: String },
}

/// Names the subject that guards one unique `identity` within a board.
pub(crate) fn reservation_id(identity: &str) -> String {
    let digest = Sha256::digest(identity.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    format!("res-{}", ulid::Ulid::from_bytes(bytes).to_string().to_ascii_lowercase())
}

fn decided(error: &anyhow::Error) -> Option<&ReservationError> {
    error.chain().find_map(|cause| cause.downcast_ref::<ReservationError>())
}

pub(crate) fn message_identity(id: &str) -> Result<String> {
    Ok(serde_json::to_string(&("message", id))?)
}

pub(crate) fn thread_identity(id: &str) -> Result<String> {
    Ok(serde_json::to_string(&("thread", id))?)
}

impl Store {
    pub(crate) async fn legacy_message_owner(&self, board: &str, id: &str) -> Result<Option<String>> {
        let index = Box::pin(Lookups::open(self)).await?;
        let homes = index.message_homes(board).await?;
        Ok(index
            .posted_message(board, &homes, id)
            .await?
            .map(|(_, prior)| prior.thread_id))
    }

    /// Reserves an explicit message id for `thread`, failing with `MessageExists` when another thread
    /// holds it. History that predates reservations is read from the message index once.
    pub(crate) async fn reserve_message_id(
        &self,
        board: &str,
        thread: &str,
        id: &str,
        fingerprint: Option<[u8; 32]>,
    ) -> Result<()> {
        self.backfill_batch_root(board, id).await?;
        let identity = message_identity(id)?;
        let legacy = || self.legacy_message_owner(board, id);
        ensure!(
            self.reserve_fingerprinted(board, &identity, thread, fingerprint, legacy)
                .await?
                == Reserved::Held,
            ThreadError::MessageExists
        );
        Ok(())
    }

    /// The current holder of `identity`: its reservation, else what pre-reservation history recorded.
    /// Reads only; it never reserves.
    pub(crate) async fn reservation_holder<F, Fut>(
        &self,
        board: &str,
        identity: &str,
        legacy: F,
    ) -> Result<Option<String>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<String>>>,
    {
        let state = Box::pin(self.state::<ReservationState, ReservationEvent>(
            board,
            Family::Reservation,
            &reservation_id(identity),
        ))
        .await?;
        match state.owner() {
            Some(owner) => Ok(Some(owner.to_owned())),
            None => legacy().await,
        }
    }

    /// Reserves `identity` for `owner`, or reports who holds it.
    ///
    /// `legacy` yields the owner recorded by history that predates reservations, if any. It runs at
    /// most once, and only while the reservation subject is still empty.
    pub(crate) async fn reserve<F, Fut>(&self, board: &str, identity: &str, owner: &str, legacy: F) -> Result<Reserved>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<String>>>,
    {
        self.reserve_fingerprinted(board, identity, owner, None, legacy).await
    }

    pub(super) async fn reserve_fingerprinted<F, Fut>(
        &self,
        board: &str,
        identity: &str,
        owner: &str,
        fingerprint: Option<[u8; 32]>,
        legacy: F,
    ) -> Result<Reserved>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<String>>>,
    {
        let key = reservation_id(identity);
        let adapter = self.aggregate(board, Family::Reservation)?;
        let mut legacy = Some(legacy);
        for _ in 0..constants::ATTEMPTS {
            if let Some(backfill) = legacy.take() {
                let state =
                    Box::pin(self.state::<ReservationState, ReservationEvent>(board, Family::Reservation, &key))
                        .await?;
                if state.owner().is_none()
                    && let Some(found) = backfill().await?
                {
                    // Preserve what the index already decided: its recorded owner holds the key. A
                    // concurrent backfill of the same owner is idempotent, so the outcome is not needed.
                    self.reserve_once(board, &adapter, &key, &found, None).await?;
                }
            }
            if let Some(outcome) = self.reserve_once(board, &adapter, &key, owner, fingerprint).await? {
                return Ok(outcome);
            }
        }
        Err(anyhow!("reservation kept changing under concurrent claims"))
    }

    /// One decision. `None` means a concurrent claimant moved the subject and the caller decides again.
    async fn reserve_once(
        &self,
        board: &str,
        adapter: &crate::aggregate::Aggregate,
        key: &str,
        owner: &str,
        fingerprint: Option<[u8; 32]>,
    ) -> Result<Option<Reserved>> {
        let command = ReservationCommand {
            key: key.to_owned(),
            owner: owner.to_owned(),
            fingerprint,
        };
        match CommandExecution::new(adapter, &command)
            .with_headers(Headers::from_entries([("board", board)])?)
            .execute()
            .await
        {
            Ok(_) => Ok(Some(Reserved::Held)),
            Err(error) => {
                let error = anyhow::Error::from(error);
                match decided(&error) {
                    Some(ReservationError::AlreadyHeld) => Ok(Some(Reserved::Held)),
                    Some(ReservationError::AlreadyReserved { owner }) => {
                        Ok(Some(Reserved::Taken { owner: owner.clone() }))
                    }
                    _ if is_revision_conflict(&error) => Ok(None),
                    _ => Err(error),
                }
            }
        }
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
