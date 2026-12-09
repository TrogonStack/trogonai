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
