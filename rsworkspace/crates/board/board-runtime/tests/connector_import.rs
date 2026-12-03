#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    thread::{ActorProfile, ConnectorOriginInput, Content},
};
use board_runtime::{
    Store, access::Caller, connector_import::ConnectorPostInput, lookup::Lookups, pull_watchers::SyncRegistration,
    test_support::Server,
};

const BOARD: &str = "brd-01jd0000000000000000000000";
const KEY: &str = "generic";

fn caller(principal: Principal) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

fn profile(name: &str) -> ActorProfile {
    ActorProfile {
        name: name.into(),
        avatar: None,
        workflow_repository: None,
        workflow_repository_id: None,
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    connector: Caller,
    channel: ChannelPath,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(Principal::Person("manager".to_owned().try_into()?));
        let connector = caller(Principal::Workload("connector".to_owned().try_into()?));
        let channel: ChannelPath = "support/generic".parse()?;
        for action in [
            BoardAction::Create {
                name: "Generic connector fixture".into(),
            },
            BoardAction::CreateChannel { path: channel.clone() },
            BoardAction::Grant(Grant {
                id: "manager".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(manager.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            }),
            BoardAction::Grant(Grant {
                id: "connector".into(),
                pattern: ChannelPattern::Exact(channel.clone()),
                grantee: Grantee::Individual(connector.access.principal.clone()),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: true,
            }),
        ] {
            store.mutate_board(BOARD, &manager, action).await?;
        }
        store
            .pull_watchers()
            .await?
            .register_with_sync(
                BOARD,
                &connector.access,
                Default::default(),
                0,
                None,
                vec![SyncRegistration {
                    key: KEY.into(),
                    platform: "generic-provider".into(),
                }],
            )
            .await?;
        Ok(Self {
            broker,
            store,
            connector,
            channel,
        })
    }

    fn post(&self) -> ConnectorPostInput<'_> {
        ConnectorPostInput {
            channel: &self.channel,
            key: KEY,
            from: Some(KEY),
            id: Some("generic-event"),
            author: "generic:user:external-user",
            display: profile("External author"),
            content: Content {
                markdown: "hello @[generic:user:mentioned]".into(),
                ..Default::default()
            },
            labels: BTreeMap::from([("source".into(), "generic-provider".into())]),
            no_sync: true,
            origin: Some(
                ConnectorOriginInput {
                    channel: Some("generic:room".into()),
                    thread: "generic:room:discussion".into(),
                    message: "message/one".into(),
                    subthread: Some("generic:subthread".into()),
                    context: Some("external context".into()),
                }
                .try_into()
                .unwrap(),
            ),
            mentioned: BTreeMap::from([
                ("generic:user:mentioned".into(), profile("Mentioned user")),
                ("generic:user:unmentioned".into(), profile("Unmentioned user")),
            ]),
            attachments: vec![],
            after: None,
        }
    }
}

#[tokio::test]
async fn generic_import_keeps_origin_labels_attachments_and_only_mentioned_actors_after_reopen() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let attachment = fixture
        .store
        .upload_attachment(
            BOARD,
            &fixture.connector,
            Some("source.txt"),
            Some("text/plain"),
            b"external file",
        )
        .await?;
    let mut input = fixture.post();
    input.attachments.push(attachment.id.clone());
    let imported = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, input)
        .await?;
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let state = reopened
        .read_thread(BOARD, &fixture.connector, &imported.thread_id)
        .await?;
    let root = state.root().unwrap();
    assert_eq!(root.labels.get("source").map(String::as_str), Some("generic-provider"));
    assert_eq!(
        root.content.as_ref().unwrap().markdown,
        "hello @[workload:connector+generic:user:mentioned]"
    );
    assert_eq!(root.content.as_ref().unwrap().attachments[0].id, attachment.id);
    let stored = serde_json::to_value(root)?;
    assert_eq!(stored["sync_import"]["origin"]["subthread"], "generic:subthread");
    assert_eq!(stored["sync_import"]["origin"]["context"], "external context");
    let observations = Lookups::open(&reopened)
        .await?
        .actor_observations(BOARD, &fixture.connector.access, None, 100)
        .await?;
    assert!(observations.iter().any(|actor| {
        actor.id == "workload:connector+generic:user:mentioned"
            && actor
                .profile
                .as_ref()
                .is_some_and(|profile| profile.name == "Mentioned user")
    }));
    assert!(
        !observations
            .iter()
            .any(|actor| actor.id.ends_with("generic:user:unmentioned"))
    );
    let mut retry = fixture.post();
    retry.origin = None;
    retry.labels.clear();
    retry.mentioned.clear();
    assert_eq!(
        reopened
            .import_connector_root(BOARD, &fixture.connector, retry)
            .await?
            .message_id,
        imported.message_id
    );
    Ok(())
}

#[tokio::test]
async fn generic_callback_without_origin_keeps_null_provenance_and_registration_authority() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let mut input = fixture.post();
    input.origin = None;
    input.from = None;
    let imported = fixture
        .store
        .import_connector_root(BOARD, &fixture.connector, input)
        .await?;
    let state = fixture
        .store
        .read_thread(BOARD, &fixture.connector, &imported.thread_id)
        .await?;
    let stored = serde_json::to_value(state.root().unwrap())?;
    assert!(stored["sync_import"]["origin"].is_null());
    assert!(stored["sync_import"]["from"].is_null());
    fixture
        .store
        .pull_watchers()
        .await?
        .register_with_sync(BOARD, &fixture.connector.access, Default::default(), 0, None, vec![])
        .await?;
    assert!(
        fixture
            .store
            .import_connector_root(BOARD, &fixture.connector, fixture.post())
            .await
            .is_err()
    );
    Ok(())
}
