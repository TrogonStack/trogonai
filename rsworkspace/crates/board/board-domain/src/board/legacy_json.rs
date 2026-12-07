use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::*;

#[derive(Debug, Serialize, Deserialize)]
enum BoardEventJson {
    Created { name: String },
    ChannelCreated { path: ChannelPath },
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
mod tests {
    use super::*;
    use crate::event_filter::EventFilter;
    use crate::watcher::{Owner, Target};

    fn roundtrip(event: BoardEvent, expected_variant: &str) {
        let value = serialize(&event, serde_json::value::Serializer).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 1);
        assert!(object.contains_key(expected_variant), "{value}");
        let decoded = deserialize(value).unwrap();
        assert_eq!(decoded, event);
    }

    #[test]
    fn every_board_event_keeps_the_legacy_feed_json_shape() {
        let path: ChannelPath = "dev/a".parse().unwrap();
        let grant = Grant {
            id: "grant".into(),
            pattern: ChannelPattern::Everywhere,
            grantee: Grantee::Everyone,
            permissions: [Permission::Read, Permission::Post].into(),
        };
        let bundle = GrantBundle {
            id: "bundle".into(),
            grantees: vec![Grantee::Everyone],
            can: BTreeMap::from([(ChannelPattern::Everywhere, GrantCan::All)]),
            match_subject_first: false,
        };
        let sync = ConnectorSyncGrant {
            channel: path.clone(),
            workload_id: "worker".to_owned().try_into().unwrap(),
            key: "slack".into(),
            enabled: true,
        };
        let source = ConnectorSourceChange::Bind(ConnectorSourceBinding::new(
            path.clone(),
            "worker".to_owned().try_into().unwrap(),
            "slack:C123".to_owned().try_into().unwrap(),
        ));
        let watcher = Watcher {
            id: "watcher".into(),
            filter: EventFilter::default(),
            target: Target::Nats("board.events".into()),
            owner: Owner {
                principal: Principal::Person("person".to_owned().try_into().unwrap()),
                github: None,
                profile: None,
                delegated_cap: None,
                delegated_until: None,
            },
        };

        roundtrip(board_event(v1::Created { name: "dev".into() }), "Created");
        roundtrip(
            board_event(v1::ChannelCreated {
                path: channel_path_to_proto(&path).into(),
            }),
            "ChannelCreated",
        );
        roundtrip(
            board_event(v1::Granted {
                grant: grant_to_proto(&grant).into(),
            }),
            "Granted",
        );
        roundtrip(
            board_event(v1::GrantBundleCreated {
                grant: grant_bundle_to_proto(&bundle).into(),
                at: 42,
            }),
            "GrantBundleCreated",
        );
        roundtrip(
            board_event(v1::GrantBundleUpdated {
                grant: grant_bundle_to_proto(&bundle).into(),
                at: 42,
            }),
            "GrantBundleUpdated",
        );
        roundtrip(
            board_event(v1::ConnectorSyncChanged {
                change: connector_sync_grant_to_proto(&sync).into(),
            }),
            "ConnectorSyncChanged",
        );
        roundtrip(
            board_event(v1::ConnectorSourceChanged {
                change: connector_source_change_to_proto(&source).into(),
            }),
            "ConnectorSourceChanged",
        );
        roundtrip(
            board_event(v1::Revoked {
                grant_id: "grant".into(),
            }),
            "Revoked",
        );
        roundtrip(
            board_event(v1::WatcherRegistered {
                watcher: watcher_to_proto(&watcher).into(),
            }),
            "WatcherRegistered",
        );
        roundtrip(
            board_event(v1::WatcherRevoked { id: "watcher".into() }),
            "WatcherRevoked",
        );
    }
}
