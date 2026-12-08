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
//! key now belongs to the first one. Owners are derived from the write itself, so a retry of one
//! logical write is the same owner.
//!
//! A write keeps the keys it acquired across its own revision-conflict retries, since a retry by the
//! same owner finds them held. When the write ends without its Thread append because it was refused
//! deterministically (another key is already taken, the decider refuses, or it runs out of attempts
//! on revision conflicts), the keys it newly acquired in any attempt are released, because the
//! append they guarded can no longer happen. A transport failure releases nothing: the append may
//! have landed.
//!
//! Backfill: history written before reservations existed has no reservation events. On a
//! reservation miss the rebuildable lookup index is consulted once, and what it holds is converted
//! into a reservation for the owner it names before the caller's own claim is decided. After that
//! the reservation subject is the authority and the index is never consulted for that key again.

use std::future::Future;

use anyhow::{Result, anyhow, ensure};
use board_domain::{
    reservation::{ReleaseCommand, ReservationCommand, ReservationError, ReservationState},
    thread::ThreadError,
};
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{CommandExecution, Headers};
use trogonai_proto::board::reservations::v1::ReservationEvent;

use crate::{Family, Store, lookup::Lookups, thread_revision::is_revision_conflict};

mod constants;

/// Outcome of a reservation claim.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reserved {
    /// This claim appended the reservation: the caller owns the key and did not before.
    Acquired,
    /// The caller already owned the key.
    Held,
    /// Another owner holds the key.
    Taken { owner: String },
}

impl Reserved {
    /// Whether the caller owns the key after the claim.
    pub(crate) fn is_owned(&self) -> bool {
        matches!(self, Self::Acquired | Self::Held)
    }
}

/// A key one write newly reserved, which it gives back if that write is refused before its append.
#[derive(Debug)]
pub(crate) struct Acquired {
    identity: String,
    owner: String,
}

impl Acquired {
    pub(crate) fn new(identity: String, owner: String) -> Self {
        Self { identity, owner }
    }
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

impl Store {
    /// Reserves an explicit message id for `thread`, failing with `MessageExists` when another thread
    /// holds it. History that predates reservations is read from the message index once.
    pub(crate) async fn reserve_message_id(&self, board: &str, thread: &str, id: &str) -> Result<()> {
        let identity = serde_json::to_string(&("message", id))?;
        let legacy = || async {
            let index = Box::pin(Lookups::open(self)).await?;
            let homes = index.message_homes(board).await?;
            Ok(index
                .posted_message(board, &homes, id)
                .await?
                .map(|(_, prior)| prior.thread_id))
        };
        ensure!(
            self.reserve(board, &identity, thread, legacy).await?.is_owned(),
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
                    self.reserve_once(board, &adapter, &key, &found).await?;
                }
            }
            if let Some(outcome) = self.reserve_once(board, &adapter, &key, owner).await? {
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
    ) -> Result<Option<Reserved>> {
        let command = ReservationCommand {
            key: key.to_owned(),
            owner: owner.to_owned(),
        };
        match CommandExecution::new(adapter, &command)
            .with_headers(Headers::from_entries([("board", board)])?)
            .execute()
            .await
        {
            Ok(_) => Ok(Some(Reserved::Acquired)),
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

    /// Gives back keys an attempt acquired when a later step refused it before its Thread append.
    ///
    /// Best effort: a release that does not land leaves the key with its owner, whose retry of the
    /// same logical write reclaims it, which is the behavior without a release.
    pub(crate) async fn release_acquired<'a>(
        &self,
        board: &str,
        acquired: impl IntoIterator<Item = &'a Acquired, IntoIter: DoubleEndedIterator>,
    ) {
        for entry in acquired.into_iter().rev() {
            let _released = self.release(board, &entry.identity, &entry.owner).await;
        }
    }

    /// Releases `identity` when `owner` holds it. Another holder, or none, leaves it untouched.
    pub(crate) async fn release(&self, board: &str, identity: &str, owner: &str) -> Result<()> {
        let adapter = self.aggregate(board, Family::Reservation)?;
        let command = ReleaseCommand {
            key: reservation_id(identity),
            owner: owner.to_owned(),
        };
        for _ in 0..constants::ATTEMPTS {
            match CommandExecution::new(&adapter, &command)
                .with_headers(Headers::from_entries([("board", board)])?)
                .execute()
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) => {
                    let error = anyhow::Error::from(error);
                    match decided(&error) {
                        Some(ReservationError::NotHeld | ReservationError::AlreadyReserved { .. }) => return Ok(()),
                        _ if is_revision_conflict(&error) => {}
                        _ => return Err(error),
                    }
                }
            }
        }
        Err(anyhow!("reservation kept changing under concurrent claims"))
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
