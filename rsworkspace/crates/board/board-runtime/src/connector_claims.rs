mod legacy;
use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ConnectorKey,
    thread::{ConnectorTarget, ThreadEvent},
};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, Store,
    caller::{AccessError, Caller},
    connector_authorization::owner,
    lookup_index::connector_locations::{Location, locations},
    reservation::{Acquired, Reserved},
};

/// The owner a location reservation records: the root, plus the native message for message locations.
fn location_owner(location: Location<'_>, root: &str, message: &str) -> String {
    match location {
        Location::Message(..) => format!("{root}/{message}"),
        Location::Thread(_) | Location::GroupMessage(..) => root.to_owned(),
    }
}

/// Whether `error` refused the write deterministically before its Thread append, so keys acquired
/// for that append can be released. Transport and storage errors do not qualify.
pub(crate) fn refused_before_write(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<ConnectorDeliveryError>(),
        Some(ConnectorDeliveryError::AlreadySynced)
    ) || matches!(error.downcast_ref::<AccessError>(), Some(AccessError::Denied))
        || matches!(
            error.downcast_ref::<board_domain::thread::ThreadError>(),
            Some(board_domain::thread::ThreadError::MessageExists)
        )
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

    /// Reserves every external location the events claim for the root that owns them.
    ///
    /// The reservation subject, not the lookup index, decides which root owns a location, so two
    /// writers racing to claim one external location for different roots cannot both succeed. The
    /// group-message alias is not reserved: it always shares its external thread with the `Thread`
    /// location of the same event, which already pins the one root.
    ///
    /// Returns the locations this call newly reserved. When one location is refused, the ones this
    /// call already acquired are released before the refusal is returned, since the Thread append
    /// they guarded will not happen.
    pub(crate) async fn reserve_connector_locations(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        events: &[ThreadEvent],
    ) -> Result<Vec<Acquired>> {
        let mut acquired = Vec::new();
        match Box::pin(self.reserve_connector_locations_into(board, caller, key, events, &mut acquired)).await {
            Ok(()) => Ok(acquired),
            Err(error) => {
                if refused_before_write(&error) {
                    self.release_acquired(board, &acquired).await;
                }
                Err(error)
            }
        }
    }

    async fn reserve_connector_locations_into(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        events: &[ThreadEvent],
        acquired: &mut Vec<Acquired>,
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
                if matches!(location, Location::GroupMessage(..)) {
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
                    Reserved::Acquired => acquired.push(Acquired::new(identity, owner)),
                    Reserved::Held => {}
                    Reserved::Taken { .. } => return Err(ConnectorDeliveryError::AlreadySynced.into()),
                }
            }
        }
        Ok(())
    }

    async fn validate_unclaimed_connector_thread(
        &self,
        board: &str,
        caller: &Caller,
        external: &str,
        root: &str,
    ) -> Result<()> {
        let deterministic = crate::slack_import::root_id(caller, external)?;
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
