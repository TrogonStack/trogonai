#[cfg(test)]
pub(crate) mod commit_pause_test_hook;
mod legacy;
use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ConnectorKey,
    thread::{ConnectorTarget, ThreadError, ThreadEvent},
};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, Store,
    caller::{AccessError, Caller},
    connector_authorization::owner,
    lookup_index::connector_locations::{Location, locations},
    reservation::{Claimed, Exclusive},
    thread_revision::is_revision_conflict,
};

/// The owner a location reservation records: the root, plus the native message for message locations.
fn location_owner(location: Location<'_>, root: &str, message: &str) -> String {
    match location {
        Location::Message(..) => format!("{root}/{message}"),
        Location::Thread(_) | Location::GroupMessage(..) | Location::ChannelMessage(..) => root.to_owned(),
    }
}

/// Whether `error` refused the write deterministically before its Thread append, so keys acquired
/// for that append can be released. A revision conflict qualifies too: the pinned append was
/// rejected, so nothing was written. Transport and storage errors do not qualify.
///
/// Every Thread decider refusal qualifies, such as a native message deleted while the write was
/// retrying. The whole chain is searched, since the decider runtime wraps a refusal it decides at
/// append time. `AlreadyApplied` and `NoChange` never qualify: they report that the write's effect
/// is already recorded.
pub(crate) fn refused_before_write(error: &anyhow::Error) -> bool {
    is_revision_conflict(error)
        || error.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<ConnectorDeliveryError>(),
                Some(
                    ConnectorDeliveryError::AlreadySynced
                        | ConnectorDeliveryError::NotTarget
                        | ConnectorDeliveryError::Invalid
                        | ConnectorDeliveryError::Conflict
                )
            ) || matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied))
                || cause.downcast_ref::<ThreadError>().is_some_and(|refusal| {
                    !matches!(refusal, ThreadError::AlreadyApplied { .. } | ThreadError::NoChange)
                })
        })
}

/// The keys one connector write claimed alone across all of its attempts, kept until the write
/// settles so it can give them back when its Thread append never lands.
#[derive(Default)]
pub(crate) struct ConnectorClaims {
    locations: Vec<ClaimedLocation>,
    message_id: Option<Exclusive>,
}

/// A connector location one write claimed alone.
struct ClaimedLocation {
    location: OwnedLocation,
    claim: Exclusive,
}

enum OwnedLocation {
    Thread(String),
    Message(String, String),
    GroupMessage(String, String),
    ChannelMessage(String, String),
}

impl OwnedLocation {
    fn new(location: Location<'_>) -> Self {
        match location {
            Location::Thread(thread) => Self::Thread(thread.to_owned()),
            Location::Message(thread, message) => Self::Message(thread.to_owned(), message.to_owned()),
            Location::GroupMessage(thread, message) => Self::GroupMessage(thread.to_owned(), message.to_owned()),
            Location::ChannelMessage(channel, message) => Self::ChannelMessage(channel.to_owned(), message.to_owned()),
        }
    }

    fn location(&self) -> Location<'_> {
        match self {
            Self::Thread(thread) => Location::Thread(thread),
            Self::Message(thread, message) => Location::Message(thread, message),
            Self::GroupMessage(thread, message) => Location::GroupMessage(thread, message),
            Self::ChannelMessage(channel, message) => Location::ChannelMessage(channel, message),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectorDeliveryError {
    #[error("external location is already synced with another native location")]
    AlreadySynced,
    #[error("message thread does not sync with this target")]
    NotTarget,
    #[error("invalid connector delivery receipt")]
    Invalid,
    #[error("connector delivery receipt conflicts with an existing receipt")]
    Conflict,
    #[error("connector delivery records are unavailable")]
    Unavailable,
}

impl Store {
    pub(crate) async fn connector_claimed_thread(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_thread: &str,
    ) -> Result<Option<String>> {
        Box::pin(async {
            owner(caller)?;
            let target: ConnectorTarget = external_thread.to_owned().try_into()?;
            ensure!(target.key() == key, AccessError::Denied);
            Box::pin(self.catch_up_connector_locations(board)).await?;
            Ok(self
                .location_with_legacy(board, caller, Location::Thread(external_thread))
                .await?
                .map(|(root, _)| root))
        })
        .await
    }

    pub(crate) async fn connector_claimed_message(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_thread: &str,
        external_message: &str,
    ) -> Result<Option<(String, String)>> {
        Box::pin(async {
            owner(caller)?;
            let target: ConnectorTarget = external_thread.to_owned().try_into()?;
            ensure!(target.key() == key, AccessError::Denied);
            Box::pin(self.catch_up_connector_locations(board)).await?;
            for location in [
                Location::GroupMessage(external_thread, external_message),
                Location::Message(external_thread, external_message),
            ] {
                if let Some(found) = self.location_with_legacy(board, caller, location).await? {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        })
        .await
    }

    /// Resolves an imported message by its external channel and message id.
    /// Slack reactions do not carry the thread timestamp, so this alias is
    /// the lookup seam for reply reactions.
    pub(crate) async fn connector_claimed_channel_message(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_channel: &str,
        external_message: &str,
    ) -> Result<Option<(String, String)>> {
        Box::pin(async {
            owner(caller)?;
            let target: ConnectorTarget = format!("{external_channel}:{external_message}").try_into()?;
            ensure!(target.key() == key, AccessError::Denied);
            Box::pin(self.catch_up_connector_locations(board)).await?;
            self.location_with_legacy(
                board,
                caller,
                Location::ChannelMessage(external_channel, external_message),
            )
            .await
        })
        .await
    }

    /// Reserves every external location the events claim for the root that owns them.
    ///
    /// The reservation subject, not the lookup index, decides which root owns a location, so two
    /// writers racing to claim one external location for different roots cannot both succeed. The
    /// group-message alias is not reserved: it always shares its external thread with the `Thread`
    /// location of the same event, which already pins the one root.
    ///
    /// Records the locations this call claimed alone in `claims`, which the write keeps across its
    /// revision-conflict retries: a later attempt by the same owner reuses those claims and acquires
    /// nothing new. The write hands `claims` to [`Self::settle_connector_claims`] once it ends, which
    /// gives them back when the Thread append they guarded never happened.
    pub(crate) async fn reserve_connector_locations(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        events: &[ThreadEvent],
        claims: &mut ConnectorClaims,
    ) -> Result<()> {
        owner(caller)?;
        let actor = caller.actor();
        for event in events {
            let wanted = locations(event);
            if wanted.is_empty() {
                continue;
            }
            Box::pin(self.catch_up_connector_locations(board)).await?;
            ensure!(caller.authored_message(&event.actor), AccessError::Denied);
            let message = event.message().context("connector event lacks its message")?;
            for location in wanted {
                let target: ConnectorTarget = location.thread().to_owned().try_into()?;
                ensure!(target.key() == key.as_str(), AccessError::Denied);
                if matches!(location, Location::GroupMessage(..) | Location::ChannelMessage(..)) {
                    continue;
                }
                let owner = location_owner(location, &event.thread_id, &message.id);
                let identity = serde_json::to_string(&("connector-location", actor.as_str(), &location))?;
                let legacy = || async {
                    Ok(self
                        .location_with_legacy(board, caller, location)
                        .await?
                        .map(|(root, claimed)| location_owner(location, &root, &claimed)))
                };
                if let Location::Thread(thread) = location
                    && self.reservation_holder(board, &identity, legacy).await?.is_none()
                {
                    self.validate_unclaimed_connector_thread(board, caller, thread, &event.thread_id)
                        .await?;
                }
                let prior = claims
                    .locations
                    .iter()
                    .map(|claimed| &claimed.claim)
                    .find(|claim| claim.guards(&identity, &owner));
                match self.claim(board, &identity, &owner, prior, legacy).await? {
                    Claimed::Exclusive(claim) => claims.locations.push(ClaimedLocation {
                        location: OwnedLocation::new(location),
                        claim,
                    }),
                    Claimed::Held => {}
                    Claimed::Taken => return Err(ConnectorDeliveryError::AlreadySynced.into()),
                }
            }
        }
        Ok(())
    }

    /// Claims the explicit message id a connector import appends into `thread`, failing with
    /// `MessageExists` when another thread holds it. The claim joins `claims`, so the id goes back
    /// with the locations when the import is refused before its append.
    pub(crate) async fn reserve_connector_message_id(
        &self,
        board: &str,
        thread: &str,
        id: &str,
        claims: &mut ConnectorClaims,
    ) -> Result<()> {
        match self
            .claim_message_id(board, thread, id, claims.message_id.as_ref())
            .await?
        {
            Claimed::Exclusive(claim) => claims.message_id = Some(claim),
            Claimed::Held => {}
            Claimed::Taken => return Err(ThreadError::MessageExists.into()),
        }
        Ok(())
    }

    /// Settles the keys a connector write claimed alone across all of its attempts.
    ///
    /// When the write was refused before its Thread append, including when it ran out of attempts on
    /// revision conflicts, the keys go back so another root or thread can claim them. An outcome that
    /// may have written, such as a transport failure, keeps them: the append may have landed.
    ///
    /// A key another write for the same owner shared before its own append stays reserved, since that
    /// write may still land. When every write sharing it is refused, the key stays with its owner,
    /// which is the behavior without a release. A location the location index already attributes to
    /// a landed Thread event stays reserved too.
    pub(crate) async fn settle_connector_claims<T>(
        &self,
        board: &str,
        caller: &Caller,
        claims: &ConnectorClaims,
        outcome: &Result<T>,
    ) {
        let Err(error) = outcome else {
            return;
        };
        if !refused_before_write(error) {
            return;
        }
        if let Some(claim) = &claims.message_id {
            let _ = self.release_exclusive(board, claim).await;
        }
        if !claims.locations.is_empty() {
            Box::pin(self.release_unlanded_locations(board, caller, &claims.locations)).await;
        }
    }

    /// Best effort: when the index cannot be read, every location stays with its owner, which is the
    /// behavior without a release.
    async fn release_unlanded_locations(&self, board: &str, caller: &Caller, claimed: &[ClaimedLocation]) {
        if Box::pin(self.catch_up_connector_locations(board)).await.is_err() {
            return;
        }
        let actor = caller.actor();
        for claimed in claimed.iter().rev() {
            if let Ok(None) = self
                .connector_location(board, &actor, claimed.location.location())
                .await
            {
                let _ = self.release_exclusive(board, &claimed.claim).await;
            }
        }
    }

    async fn validate_unclaimed_connector_thread(
        &self,
        board: &str,
        caller: &Caller,
        external: &str,
        root: &str,
    ) -> Result<()> {
        let deterministic = crate::connector_identity::root_id(caller, external)?;
        let adapter = self.aggregate(board, Family::Thread)?;
        match adapter
            .0
            .subject_resolver()
            .resolve_subject_state(&self.stream, &deterministic)
            .await
        {
            Ok(physical) => ensure!(
                physical.current_position.is_none() || deterministic == root,
                ConnectorDeliveryError::AlreadySynced
            ),
            Err(crate::ResolveError::Displaced | crate::ResolveError::Deleted) => {
                return Err(ConnectorDeliveryError::AlreadySynced.into());
            }
            Err(error) => return Err(error.into()),
        }
        ensure!(
            !self.has_issue_reservation(board, &deterministic).await? || deterministic == root,
            ConnectorDeliveryError::AlreadySynced
        );
        Ok(())
    }
}
