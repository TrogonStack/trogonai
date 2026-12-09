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
    reservation::{Acquired, Reserved},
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
/// The whole chain is searched, since the decider runtime wraps a refusal it decides at append time.
/// `AlreadyApplied` never qualifies: it reports that this same write already landed.
pub(crate) fn refused_before_write(error: &anyhow::Error) -> bool {
    is_revision_conflict(error)
        || error.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<ConnectorDeliveryError>(),
                Some(ConnectorDeliveryError::AlreadySynced)
            ) || matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied))
                || matches!(
                    cause.downcast_ref::<ThreadError>(),
                    Some(ThreadError::MessageExists | ThreadError::ReplyConflict | ThreadError::KeyConflict)
                )
        })
}

/// A connector location one write newly reserved, kept until the write settles so the write can give
/// it back when its Thread append never lands.
pub(crate) struct ClaimedLocation {
    location: OwnedLocation,
    acquired: Acquired,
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
    /// Appends the locations this call newly reserved to `claimed`, which the write keeps across its
    /// revision-conflict retries: a later attempt by the same owner finds them held and acquires
    /// nothing new. The write hands `claimed` to [`Self::settle_connector_claims`] once it ends, which
    /// gives them back when the Thread append they guarded never happened.
    pub(crate) async fn reserve_connector_locations(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        events: &[ThreadEvent],
        claimed: &mut Vec<ClaimedLocation>,
    ) -> Result<()> {
        owner(caller)?;
        let actor = caller.actor();
        for event in events {
            let claims = locations(event);
            if claims.is_empty() {
                continue;
            }
            Box::pin(self.catch_up_connector_locations(board)).await?;
            ensure!(caller.authored_message(&event.actor), AccessError::Denied);
            let message = event.message().context("connector event lacks its message")?;
            for location in claims {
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
                match self.reserve(board, &identity, &owner, legacy).await? {
                    Reserved::Acquired => claimed.push(ClaimedLocation {
                        location: OwnedLocation::new(location),
                        acquired: Acquired::new(identity, owner),
                    }),
                    Reserved::Held => {}
                    Reserved::Taken { .. } => return Err(ConnectorDeliveryError::AlreadySynced.into()),
                }
            }
        }
        Ok(())
    }

    /// Settles the locations a connector write reserved across all of its attempts.
    ///
    /// When the write was refused before its Thread append, including when it ran out of attempts on
    /// revision conflicts, the locations go back so another root can claim them. An outcome that may
    /// have written, such as a transport failure, keeps them: the append may have landed.
    ///
    /// A location the location index already attributes to a landed Thread event stays reserved too.
    /// Owners are derived from the logical write, so a concurrent retry of the same write finds this
    /// write's reservation held, lands, and moves the Thread under this one, which is then refused.
    pub(crate) async fn settle_connector_claims<T>(
        &self,
        board: &str,
        caller: &Caller,
        claimed: &[ClaimedLocation],
        outcome: &Result<T>,
    ) {
        if let Err(error) = outcome
            && !claimed.is_empty()
            && refused_before_write(error)
        {
            Box::pin(self.release_unlanded_locations(board, caller, claimed)).await;
        }
    }

    /// Best effort, like [`Self::release_acquired`]: when the index cannot be read, every location
    /// stays with its owner, which is the behavior without a release.
    async fn release_unlanded_locations(&self, board: &str, caller: &Caller, claimed: &[ClaimedLocation]) {
        if Box::pin(self.catch_up_connector_locations(board)).await.is_err() {
            return;
        }
        let actor = caller.actor();
        let mut unlanded = Vec::with_capacity(claimed.len());
        for claim in claimed {
            if let Ok(None) = self.connector_location(board, &actor, claim.location.location()).await {
                unlanded.push(&claim.acquired);
            }
        }
        self.release_acquired(board, unlanded).await;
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
