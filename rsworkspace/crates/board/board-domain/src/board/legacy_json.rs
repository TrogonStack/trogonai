use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::*;

#[derive(Debug, Serialize, Deserialize)]
enum BoardEventJson {
    Created { name: String },
    ChannelCreated { path: ChannelPath },
    TransferPermitAcquired(Box<v1::TransferPermitAcquired>),
    TransferPermitReleased(v1::TransferPermitReleased),
    AuthorizationChangePending(v1::AuthorizationChangePending),
    SourceTransferAdmissionRecorded(v1::SourceTransferAdmissionRecorded),
    AuthorizationChangeCompleted(v1::AuthorizationChangeCompleted),
    Granted(Grant),
    GrantBundleCreated { grant: GrantBundle, at: i64 },
    GrantBundleUpdated { grant: GrantBundle, at: i64 },
    ConnectorSyncChanged(ConnectorSyncGrant),
    ConnectorSourceChanged(ConnectorSourceChange),
    Revoked { grant_id: String },
    WatcherRegistered(Box<Watcher>),
    WatcherRevoked { id: String },
}

impl TryFrom<&BoardEvent> for BoardEventJson {
    type Error = BoardStateError;

    fn try_from(value: &BoardEvent) -> Result<Self, Self::Error> {
        match value.event.as_ref().ok_or(BoardStateError::MissingField("event"))? {
            BoardEventCase::Created(event) => Ok(Self::Created {
                name: event.name.clone(),
            }),
            BoardEventCase::ChannelCreated(event) => Ok(Self::ChannelCreated {
                path: event
                    .path
                    .as_option()
                    .ok_or(BoardStateError::MissingField("channel_created.path"))?
                    .try_into()?,
            }),
            BoardEventCase::Granted(event) => Ok(Self::Granted(
                event
                    .grant
                    .as_option()
                    .ok_or(BoardStateError::MissingField("granted.grant"))?
                    .try_into()?,
            )),
            BoardEventCase::GrantBundleCreated(event) => Ok(Self::GrantBundleCreated {
                grant: event
                    .grant
                    .as_option()
                    .ok_or(BoardStateError::MissingField("grant_bundle.grant"))?
                    .try_into()?,
                at: event.at,
            }),
            BoardEventCase::GrantBundleUpdated(event) => Ok(Self::GrantBundleUpdated {
                grant: event
                    .grant
                    .as_option()
                    .ok_or(BoardStateError::MissingField("grant_bundle.grant"))?
                    .try_into()?,
                at: event.at,
            }),
            BoardEventCase::ConnectorSyncChanged(event) => Ok(Self::ConnectorSyncChanged(
                event
                    .change
                    .as_option()
                    .ok_or(BoardStateError::MissingField("connector_sync.change"))?
                    .try_into()?,
            )),
            BoardEventCase::ConnectorSourceChanged(event) => Ok(Self::ConnectorSourceChanged(
                event
                    .change
                    .as_option()
                    .ok_or(BoardStateError::MissingField("connector_source.change"))?
                    .try_into()?,
            )),
            BoardEventCase::TransferPermitAcquired(event) => Ok(Self::TransferPermitAcquired(event.clone())),
            BoardEventCase::TransferPermitReleased(event) => Ok(Self::TransferPermitReleased(*event.clone())),
            BoardEventCase::AuthorizationChangePending(event) => Ok(Self::AuthorizationChangePending(*event.clone())),
            BoardEventCase::SourceTransferAdmissionRecorded(event) => {
                Ok(Self::SourceTransferAdmissionRecorded(*event.clone()))
            }
            BoardEventCase::AuthorizationChangeCompleted(event) => {
                Ok(Self::AuthorizationChangeCompleted(*event.clone()))
            }
            BoardEventCase::Revoked(event) => Ok(Self::Revoked {
                grant_id: event.grant_id.clone(),
            }),
            BoardEventCase::WatcherRegistered(event) => Ok(Self::WatcherRegistered(Box::new(
                event
                    .watcher
                    .as_option()
                    .ok_or(BoardStateError::MissingField("watcher_registered.watcher"))?
                    .try_into()?,
            ))),
            BoardEventCase::WatcherRevoked(event) => Ok(Self::WatcherRevoked { id: event.id.clone() }),
        }
    }
}

impl TryFrom<BoardEventJson> for BoardEvent {
    type Error = BoardStateError;

    fn try_from(value: BoardEventJson) -> Result<Self, Self::Error> {
        Ok(match value {
            BoardEventJson::Created { name } => board_event(v1::Created { name }),
            BoardEventJson::ChannelCreated { path } => board_event(v1::ChannelCreated {
                path: channel_path_to_proto(&path).into(),
            }),
            BoardEventJson::Granted(grant) => board_event(v1::Granted {
                grant: grant_to_proto(&grant).into(),
            }),
            BoardEventJson::GrantBundleCreated { grant, at } => board_event(v1::GrantBundleCreated {
                grant: grant_bundle_to_proto(&grant).into(),
                at,
            }),
            BoardEventJson::GrantBundleUpdated { grant, at } => board_event(v1::GrantBundleUpdated {
                grant: grant_bundle_to_proto(&grant).into(),
                at,
            }),
            BoardEventJson::ConnectorSyncChanged(change) => board_event(v1::ConnectorSyncChanged {
                change: connector_sync_grant_to_proto(&change).into(),
            }),
            BoardEventJson::ConnectorSourceChanged(change) => board_event(v1::ConnectorSourceChanged {
                change: connector_source_change_to_proto(&change).into(),
            }),
            BoardEventJson::TransferPermitAcquired(event) => board_event(*event),
            BoardEventJson::TransferPermitReleased(event) => board_event(event),
            BoardEventJson::AuthorizationChangePending(event) => board_event(event),
            BoardEventJson::SourceTransferAdmissionRecorded(event) => board_event(event),
            BoardEventJson::AuthorizationChangeCompleted(event) => board_event(event),
            BoardEventJson::Revoked { grant_id } => board_event(v1::Revoked { grant_id }),
            BoardEventJson::WatcherRegistered(watcher) => board_event(v1::WatcherRegistered {
                watcher: watcher_to_proto(&watcher).into(),
            }),
            BoardEventJson::WatcherRevoked { id } => board_event(v1::WatcherRevoked { id }),
        })
    }
}

pub fn serialize<S>(event: &BoardEvent, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    BoardEventJson::try_from(event)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

pub fn deserialize<'de, D>(deserializer: D) -> Result<BoardEvent, D::Error>
where
    D: Deserializer<'de>,
{
    BoardEvent::try_from(BoardEventJson::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests;
