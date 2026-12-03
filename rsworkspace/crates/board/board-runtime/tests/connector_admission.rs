#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;

use board_domain::{
    board::{AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorKey, ConnectorSourceBinding, ConnectorSourceChange, ConnectorSyncGrant, ExternalChannel, Grant, Grantee, Permission, Principal},
    thread::{ActorProfile, Content, SlackImportOrigin, ThreadAction},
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
    fn import_request<'a>(&'a self, id: &'a str) -> SlackRootImport<'a> {
        SlackRootImport {
            channel: &self.channel,
            key: KEY,
            id,
            external_thread: EXTERNAL_THREAD,
            actor_profile: "support:user:U0123ABC",
            display: ActorProfile { name: "Ada".into(), avatar: None, workflow_repository: None, workflow_repository_id: None },
            content: Content { markdown: "Linked source".into(), ..Default::default() },
            origin: Some(SlackImportOrigin { channel: EXTERNAL_CHANNEL.into(), thread: EXTERNAL_THREAD.into(), message: "1730000000.000001".into() }),
            no_sync: false,
        }
    }

    async fn bind(&self) -> anyhow::Result<()> {
        let key = ConnectorKey::try_from(KEY.to_owned())?;
        let external = ExternalChannel::new(&key, EXTERNAL_CHANNEL.to_owned())?;
        let binding = ConnectorSourceBinding::new(self.channel.clone(), "connector".to_owned().try_into()?, external);
        self.store.mutate_board(BOARD, &self.manager, BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(binding))).await?;
        Ok(())
    }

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
        let receipt = self.store.import_slack_root(BOARD, &self.connector, self.import_request("linked-root")).await?;
        Ok(receipt.message_id)
    }
}

#[tokio::test]
async fn an_admitted_import_rechecks_identity_location_and_current_source_rights() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.bind().await?;
    let admission = fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await?;
    assert!(fixture.store.import_admitted_slack_root("brd-01jd0000000000000000000001", &fixture.connector, &admission, fixture.import_request("guarded")).await.is_err());
    let mut other = fixture.connector.clone();
    other.access.principal = Principal::Workload("other".to_owned().try_into()?);
    assert!(fixture.store.import_admitted_slack_root(BOARD, &other, &admission, fixture.import_request("guarded")).await.is_err());
    let mut narrowed = fixture.connector.clone();
    narrowed.access.role_cap.remove(&Permission::Post);
    assert!(fixture.store.import_admitted_slack_root(BOARD, &narrowed, &admission, fixture.import_request("guarded")).await.is_err());
    let wrong: ChannelPath = "support/other".parse()?;
    let mut request = fixture.import_request("guarded");
    request.channel = &wrong;
    assert!(fixture.store.import_admitted_slack_root(BOARD, &fixture.connector, &admission, request).await.is_err());
    for kind in 0..4 {
        let mut request = fixture.import_request("guarded");
        match kind {
            0 => request.key = "other",
            1 => request.external_thread = "support:C0123ABC:other",
            2 => request.origin.as_mut().unwrap().channel = "support:OTHER".into(),
            _ => request.origin = None,
        }
        assert!(fixture.store.import_admitted_slack_root(BOARD, &fixture.connector, &admission, request).await.is_err());
    }
    fixture.store.mutate_board(BOARD, &fixture.manager, BoardAction::SetConnectorSync(ConnectorSyncGrant {
        channel: fixture.channel.clone(), workload_id: "connector".to_owned().try_into()?, key: KEY.into(), enabled: false,
    })).await?;
    assert!(fixture.store.import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded")).await.is_err());
    fixture.store.mutate_board(BOARD, &fixture.manager, BoardAction::SetConnectorSync(ConnectorSyncGrant {
        channel: fixture.channel.clone(), workload_id: "connector".to_owned().try_into()?, key: KEY.into(), enabled: true,
    })).await?;
    assert!(fixture.store.import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded")).await.is_err());
    fixture.bind().await?;
    let receipt = fixture.store.import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded")).await?;
    let replay = fixture.store.import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded")).await?;
    assert_eq!(receipt.message_id, replay.message_id);
    assert_eq!(fixture.store.find_slack_root(BOARD, &fixture.connector, EXTERNAL_THREAD, None).await?.unwrap().1, receipt.message_id);
    Ok(())
}

#[tokio::test]
async fn an_exact_manager_binding_admits_only_an_authorized_absent_root() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    assert!(fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await.is_err());
    fixture.bind().await?;
    assert_eq!(fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await?.channel(), &fixture.channel);
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    assert_eq!(reopened.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await?.channel(), &fixture.channel);
    assert!(fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, "support:OTHER", EXTERNAL_THREAD).await.is_err());
    assert!(fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, "support:C0123ABC-other:1730000000.000001").await.is_err());
    let mut profiled = fixture.connector.clone();
    profiled.profile = Some("profile".into());
    let mut delegated = fixture.connector.clone();
    delegated.access.delegated_cap = Some(delegated.access.role_cap.clone());
    let mut narrowed = fixture.connector.clone();
    narrowed.access.role_cap.remove(&Permission::Post);
    for denied in [profiled, delegated, narrowed] {
        assert!(fixture.store.admit_connector_source(BOARD, &denied, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await.is_err());
    }
    let id = fixture.import().await?;
    let (thread, _) = fixture.store.find_slack_root(BOARD, &fixture.connector, EXTERNAL_THREAD, None).await?.unwrap();
    let author = Caller { profile: Some("support:user:U0123ABC".into()), ..fixture.connector.clone() };
    fixture.store.write_vercel_message(BOARD, &author, &thread, None, ThreadAction::Delete { id, if_revision: None }).await?;
    assert!(fixture.store.admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD).await.is_err());
    Ok(())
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
