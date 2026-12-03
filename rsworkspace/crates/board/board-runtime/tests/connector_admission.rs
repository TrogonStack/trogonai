#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;

use board_domain::{
    board::{AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission, Principal},
    thread::{ActorProfile, Content, SlackImportOrigin},
};
use board_runtime::{Store, access::{Caller, SlackRootImport}, test_support::Server};

const BOARD: &str = "brd-01jd0000000000000000000000";
const CHANNEL: &str = "support/slack";
const KEY: &str = "support";
const EXTERNAL_CHANNEL: &str = "support:C0123ABC";
const EXTERNAL_THREAD: &str = "support:C0123ABC:1730000000.000001";

struct Fixture {
    broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
    channel: ChannelPath,
}

fn caller(principal: Principal, rights: &[Permission]) -> Caller {
    let can_create_board = matches!(principal, Principal::Person(_));
    Caller {
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            role_cap: rights.iter().copied().collect(),
            delegated_cap: None,
        },
        can_create_board,
        profile: None,
        profile_details: None,
        credential_until: None,
    }
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(
            Principal::Person("manager".to_owned().try_into()?),
            &[Permission::Read, Permission::Post, Permission::Manage],
        );
        let connector = caller(
            Principal::Workload("connector".to_owned().try_into()?),
            &[Permission::Read, Permission::Post],
        );
        let channel: ChannelPath = CHANNEL.parse()?;
        for action in [
            BoardAction::Create { name: "Connector source fixture".into() },
            BoardAction::CreateChannel { path: channel.clone() },
            BoardAction::Grant(Grant {
                id: "channel-manager".into(),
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
        Ok(Self { broker, store, manager, connector, channel })
    }

    async fn import(&self) -> anyhow::Result<String> {
        let receipt = self.store.import_slack_root(BOARD, &self.connector, SlackRootImport {
            channel: &self.channel,
            key: KEY,
            id: "linked-root",
            external_thread: EXTERNAL_THREAD,
            actor_profile: "support:user:U0123ABC",
            display: ActorProfile { name: "Ada".into(), avatar: None, workflow_repository: None, workflow_repository_id: None },
            content: Content { markdown: "Linked source".into(), ..Default::default() },
            origin: Some(SlackImportOrigin { channel: EXTERNAL_CHANNEL.into(), thread: EXTERNAL_THREAD.into(), message: "1730000000.000001".into() }),
            no_sync: false,
        }).await?;
        Ok(receipt.message_id)
    }
}

#[tokio::test]
async fn an_existing_authorized_import_retains_its_recorded_channel() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.import().await?;
    let admitted = fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await?;
    assert_eq!(admitted.channel(), &fixture.channel);
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    assert_eq!(reopened.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await?.channel(), &fixture.channel);
    let mut narrowed = fixture.connector.clone();
    narrowed.access.role_cap.remove(&Permission::Post);
    assert!(fixture.store.admit_connector_source(BOARD, &narrowed, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await.is_err());
    fixture.store.mutate_board(BOARD, &fixture.manager, BoardAction::SetConnectorSync(ConnectorSyncGrant {
        channel: fixture.channel.clone(), workload_id: "connector".to_owned().try_into()?, key: KEY.into(), enabled: false,
    })).await?;
    assert!(fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await.is_err());
    Ok(())
}
