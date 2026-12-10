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
//! Another write for the same owner can rely on a key the first write acquired, and the reservation
//! subject cannot fence that write's later Thread append. So a releasable key is claimed with
//! [`Store::claim`]: the first write reserves it with a fingerprint only it knows, and a second
//! write for the same owner shares the key before it appends, which drops that fingerprint. The
//! first write releases with its fingerprint, so its release either lands before the share, and
//! the second write reserves the key again, or finds the key shared and leaves it held.
//!
//! Backfill: history written before reservations existed has no reservation events. On a
//! reservation miss the rebuildable lookup index is consulted once, and what it holds is converted
//! into a reservation for the owner it names before the caller's own claim is decided. After that
//! the reservation subject is the authority and the index is never consulted for that key again.

use std::future::Future;

use anyhow::{Context, Result, anyhow};
use board_domain::reservation::{
    ReleaseCommand, ReservationCommand, ReservationError, ReservationState, ShareReservation,
};
use sha2::{Digest, Sha256};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, Headers};
use trogonai_proto::board::reservations::v1::ReservationEvent;

use crate::{Family, Store, thread_revision::is_revision_conflict};

#[cfg(test)]
pub(crate) mod claim_pause_test_hook;
mod constants;
mod transfer;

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

/// A key one write reserved with a fingerprint only it knows, so it can give the key back while no
/// other write for the same owner relies on it.
#[derive(Debug)]
pub(crate) struct Exclusive {
    identity: String,
    owner: String,
    fingerprint: [u8; 32],
}

impl Exclusive {
    /// Whether this claim guards `identity` for `owner`, so a retry of the same write reuses it.
    pub(crate) fn guards(&self, identity: &str, owner: &str) -> bool {
        self.identity == identity && self.owner == owner
    }
}

/// Outcome of [`Store::claim`].
#[derive(Debug)]
pub(crate) enum Claimed {
    /// This write reserved the key and alone may give it back.
    Exclusive(Exclusive),
    /// The owner already held the key: this write's earlier claim, or one shared with other writes.
    Held,
    /// Another owner holds the key.
    Taken,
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

    /// Claims `identity` for `owner` so the claim can be given back with [`Self::release_exclusive`].
    ///
    /// `prior` is the claim an earlier attempt of the same write acquired, if any: its fingerprint is
    /// reused, so the retry finds the key held instead of sharing it with itself. A key the owner
    /// holds under another fingerprint is shared before this write relies on it.
    pub(crate) async fn claim<F, Fut>(
        &self,
        board: &str,
        identity: &str,
        owner: &str,
        prior: Option<&Exclusive>,
        legacy: F,
    ) -> Result<Claimed>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<String>>>,
    {
        let fingerprint = match prior {
            Some(prior) => prior.fingerprint,
            None => {
                let mut fingerprint = [0; 32];
                getrandom::fill(&mut fingerprint).context("reservation entropy unavailable")?;
                fingerprint
            }
        };
        // `None` means another write for the same owner holds the key under its own fingerprint.
        let classify = |outcome: Reserved| match outcome {
            Reserved::Acquired => Some(Claimed::Exclusive(Exclusive {
                identity: identity.to_owned(),
                owner: owner.to_owned(),
                fingerprint,
            })),
            Reserved::Held => Some(Claimed::Held),
            Reserved::Taken { owner: holder } if holder != owner => Some(Claimed::Taken),
            Reserved::Taken { .. } => None,
        };
        let mut outcome = self
            .reserve_fingerprinted(board, identity, owner, Some(fingerprint), legacy)
            .await?;
        for _ in 0..constants::ATTEMPTS {
            if let Some(claimed) = classify(outcome) {
                return Ok(claimed);
            }
            #[cfg(test)]
            claim_pause_test_hook::wait(identity).await;
            match self.share(board, identity, owner).await? {
                Some(shared) => return Ok(shared),
                // The other write released the key first, so this one reserves it again.
                None => {
                    #[cfg(test)]
                    claim_pause_test_hook::wait(identity).await;
                    outcome = self
                        .reserve_fingerprinted(board, identity, owner, Some(fingerprint), || async { Ok(None) })
                        .await?;
                }
            }
        }
        // The last reservation is classified too: a key it acquired must be returned so the write
        // can release it.
        if let Some(claimed) = classify(outcome) {
            return Ok(claimed);
        }
        Err(anyhow!("reservation kept changing under concurrent claims"))
    }

    /// Shares a key `owner` holds under another fingerprint. `None` means nobody holds it any more.
    async fn share(&self, board: &str, identity: &str, owner: &str) -> Result<Option<Claimed>> {
        let adapter = self.aggregate(board, Family::Reservation)?;
        let key = reservation_id(identity);
        match CommandExecution::new(&adapter, &ShareReservation { key: &key, owner })
            .with_headers(Headers::from_entries([("board", board)])?)
            .with_conflict_retry(ConflictRetryLimit::try_new(constants::SHARE_CONFLICT_RETRIES)?)
            .execute()
            .await
        {
            Ok(_) | Err(CommandError::Decide(ReservationError::AlreadyHeld)) => Ok(Some(Claimed::Held)),
            Err(CommandError::Decide(ReservationError::AlreadyReserved { .. })) => Ok(Some(Claimed::Taken)),
            Err(CommandError::Decide(ReservationError::NotHeld)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Gives back a key this write claimed alone. A key another write now shares stays held.
    pub(crate) async fn release_exclusive(&self, board: &str, claim: &Exclusive) -> Result<()> {
        self.release(board, &claim.identity, &claim.owner, Some(claim.fingerprint))
            .await
    }

    /// Releases `identity` when `owner` holds it. Another holder, or none, leaves it untouched, and so
    /// does a `fingerprint` the key no longer carries.
    pub(crate) async fn release(
        &self,
        board: &str,
        identity: &str,
        owner: &str,
        fingerprint: Option<[u8; 32]>,
    ) -> Result<()> {
        let adapter = self.aggregate(board, Family::Reservation)?;
        let command = ReleaseCommand {
            key: reservation_id(identity),
            owner: owner.to_owned(),
            fingerprint,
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
                        Some(
                            ReservationError::NotHeld
                            | ReservationError::Shared
                            | ReservationError::AlreadyReserved { .. },
                        ) => return Ok(()),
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
