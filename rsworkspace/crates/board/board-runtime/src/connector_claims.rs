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
};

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
                .connector_location(board, &caller.actor(), Location::Thread(external_thread))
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
            let actor = caller.actor();
            for location in [
                Location::GroupMessage(external_thread, external_message),
                Location::Message(external_thread, external_message),
            ] {
                if let Some(found) = self.connector_location(board, &actor, location).await? {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        })
        .await
    }

    pub(crate) async fn validate_connector_locations(
        &self,
        board: &str,
        caller: &Caller,
        key: &ConnectorKey,
        events: &[ThreadEvent],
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
                if let Some((root, claimed_message)) = self.connector_location(board, &actor, location).await? {
                    ensure!(
                        root == event.thread_id
                            && (!matches!(location, Location::Message(..)) || claimed_message == message.id),
                        ConnectorDeliveryError::AlreadySynced
                    );
                } else if let Location::Thread(thread) = location {
                    self.validate_unclaimed_connector_thread(board, caller, thread, &event.thread_id)
                        .await?;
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
            Err(crate::ResolveError::Displaced) => return Err(ConnectorDeliveryError::AlreadySynced.into()),
            Err(error) => return Err(error.into()),
        }
        ensure!(
            !self.has_issue_reservation(board, &deterministic).await? || deterministic == root,
            ConnectorDeliveryError::AlreadySynced
        );
        Ok(())
    }
}
