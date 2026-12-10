#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;

use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorKey, ConnectorSourceBinding,
        ConnectorSourceChange, ConnectorSyncGrant, ExternalChannel, Grant, Grantee, Permission, Principal,
    },
    thread::{ActorProfile, Content, SlackImportOrigin, ThreadAction},
};
use board_runtime::{
    Store,
    access::{AccessError, Caller, SlackRootImport},
    issues::deletion::DeletedIssue,
    test_support::Server,
};
use buffa::Message;
use trogonai_proto::{board::v1 as board_v1, issues::v1};

const BOARD: &str = "brd-01jd0000000000000000000000";
const CHANNEL: &str = "support/slack";
const KEY: &str = "support";
const EXTERNAL_CHANNEL: &str = "support:C0123ABC";
const EXTERNAL_THREAD: &str = "support:C0123ABC:1730000000.000001";

fn proto_tombstone(tombstone: &DeletedIssue) -> v1::DeletedIssue {
    let kind = match &tombstone.principal {
        Principal::Person(id) => board_v1::__buffa::oneof::principal::Kind::Person(Box::new(board_v1::PrincipalId {
            value: id.as_str().into(),
        })),
        Principal::Workload(id) => {
            board_v1::__buffa::oneof::principal::Kind::Workload(Box::new(board_v1::PrincipalId {
                value: id.as_str().into(),
            }))
        }
    };
    v1::DeletedIssue {
        id: tombstone.id.clone(),
        number: tombstone.number,
        revision: tombstone.revision,
        channel: board_v1::ChannelPath {
            value: tombstone.channel.as_str().into(),
        }
        .into(),
        actor: tombstone.actor.clone(),
        principal: board_v1::Principal { kind: Some(kind) }.into(),
        deleted_at_ms: tombstone.deleted_at_ms,
    }
}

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
    async fn root_location(&self) -> anyhow::Result<String> {
        self.import().await?;
        Ok(self
            .store
            .find_slack_root(BOARD, &self.connector, EXTERNAL_THREAD, None)
            .await?
            .unwrap()
            .0)
    }

    fn tombstone(&self, thread: &str) -> DeletedIssue {
        DeletedIssue {
            id: thread.into(),
            number: 1,
            revision: 2,
            channel: self.channel.clone(),
            actor: self.manager.actor(),
            principal: self.manager.access.principal.clone(),
            deleted_at_ms: 1,
        }
    }

    fn publish_tombstone(&self, thread: &str) -> Vec<u8> {
        let tombstone = self.tombstone(thread);
        v1::IssueDeleted {
            deleted: proto_tombstone(&tombstone).into(),
        }
        .encode_to_vec()
    }

    fn import_request<'a>(&'a self, id: &'a str) -> SlackRootImport<'a> {
        SlackRootImport {
            channel: &self.channel,
            key: KEY,
            id,
            external_thread: EXTERNAL_THREAD,
            actor_profile: "support:user:U0123ABC",
            display: ActorProfile {
                name: "Ada".into(),
                avatar: None,
                workflow_repository: None,
                workflow_repository_id: None,
            },
            content: Content {
                markdown: "Linked source".into(),
                ..Default::default()
            },
            origin: Some(SlackImportOrigin {
                channel: EXTERNAL_CHANNEL.into(),
                thread: EXTERNAL_THREAD.into(),
                message: "1730000000.000001".into(),
            }),
            no_sync: false,
        }
    }

    async fn bind(&self) -> anyhow::Result<()> {
        let key = ConnectorKey::try_from(KEY.to_owned())?;
        let external = ExternalChannel::new(&key, EXTERNAL_CHANNEL.to_owned())?;
        let binding = ConnectorSourceBinding::new(self.channel.clone(), "connector".to_owned().try_into()?, external);
        self.store
            .mutate_board(
                BOARD,
                &self.manager,
                BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(binding)),
            )
            .await?;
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
            BoardAction::Create {
                name: "Connector source fixture".into(),
            },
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
        Ok(Self {
            broker,
            store,
            manager,
            connector,
            channel,
        })
    }

    async fn import(&self) -> anyhow::Result<String> {
        let receipt = self
            .store
            .import_slack_root(BOARD, &self.connector, self.import_request("linked-root"))
            .await?;
        Ok(receipt.message_id)
    }
}

#[tokio::test]
async fn retained_deletion_and_transfer_locations_are_denied_without_source_fallback() -> anyhow::Result<()> {
    for transferred in [false, true] {
        let fixture = Fixture::start().await?;
        fixture.bind().await?;
        let thread = fixture.root_location().await?;
        let js = fixture.broker.jetstream().await;
        if transferred {
            js.publish(
                format!("trogonai.board.v1.events.{BOARD}.issue_home.{thread}"),
                v1::IssueLocation {
                    board: BOARD.into(),
                    id: thread.clone(),
                    number: 1,
                }
                .encode_to_vec()
                .into(),
            )
            .await?
            .await?;
            let transfer = v1::Transfer {
                receipt: v1::TransferReceipt {
                    transfer_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    source: v1::IssueLocation {
                        board: BOARD.into(),
                        id: thread.clone(),
                        number: 1,
                    }
                    .into(),
                    destination: v1::IssueLocation {
                        board: "brd-01jd0000000000000000000001".into(),
                        id: thread.clone(),
                        number: 1,
                    }
                    .into(),
                    revision: 2,
                }
                .into(),
                home: BOARD.into(),
                home_number: 1,
                channel: board_v1::ChannelPath {
                    value: fixture.channel.as_str().into(),
                }
                .into(),
                actor: "manager".into(),
                key: "retained-transfer".into(),
                expected: None,
            };
            js.publish(
                format!("trogonai.board.v1.events.{BOARD}.issue_owner.{thread}"),
                transfer.encode_to_vec().into(),
            )
            .await?
            .await?;
        } else {
            js.publish(
                format!("trogonai.board.v1.events.{BOARD}.issue_deleted.{thread}"),
                proto_tombstone(&fixture.tombstone(&thread)).encode_to_vec().into(),
            )
            .await?
            .await?;
        }
        let denied = fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(denied.downcast_ref(), Some(AccessError::Denied)),
            "retained unavailable roots must be a denial, never a new-source candidate"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_issue_ledger_reservation_is_not_physical_absence() -> anyhow::Result<()> {
    let discovery = Fixture::start().await?;
    let thread = discovery.root_location().await?;
    let fixture = Fixture::start().await?;
    fixture.bind().await?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Nats-Msg-Id", "019d0000-0000-7000-8000-000000000001");
    headers.insert("Trogon-Event-Type", "issue.deleted");
    headers.insert("Trogon-Header-actor", "manager");
    fixture
        .broker
        .jetstream()
        .await
        .publish_with_headers(
            format!("trogonai.board.v1.events.{BOARD}.issue.issues"),
            headers,
            fixture.publish_tombstone(&thread).into(),
        )
        .await?
        .await?;
    let denied = fixture
        .store
        .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
        .await
        .err()
        .unwrap();
    assert!(matches!(denied.downcast_ref(), Some(AccessError::Denied)), "{denied:#}");
    Ok(())
}

#[tokio::test]
async fn existing_roots_keep_their_channel_when_source_bindings_move() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.bind().await?;
    fixture.import().await?;
    let absent_thread = "support:C0123ABC:1730000000.000002";
    let stale = fixture
        .store
        .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, absent_thread)
        .await?;
    let moved: ChannelPath = "support/moved".parse()?;
    for action in [
        BoardAction::CreateChannel { path: moved.clone() },
        BoardAction::Grant(Grant {
            id: "moved-manager".into(),
            pattern: ChannelPattern::Exact(moved.clone()),
            grantee: Grantee::Individual(fixture.manager.access.principal.clone()),
            permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
        }),
        BoardAction::Grant(Grant {
            id: "moved-connector".into(),
            pattern: ChannelPattern::Exact(moved.clone()),
            grantee: Grantee::Individual(fixture.connector.access.principal.clone()),
            permissions: BTreeSet::from([Permission::Read, Permission::Post]),
        }),
        BoardAction::SetConnectorSync(ConnectorSyncGrant {
            channel: moved.clone(),
            workload_id: "connector".to_owned().try_into()?,
            key: KEY.into(),
            enabled: true,
        }),
    ] {
        fixture.store.mutate_board(BOARD, &fixture.manager, action).await?;
    }
    let key = ConnectorKey::try_from(KEY.to_owned())?;
    let source = ExternalChannel::new(&key, EXTERNAL_CHANNEL.to_owned())?;
    let binding =
        |channel| ConnectorSourceBinding::new(channel, "connector".to_owned().try_into().unwrap(), source.clone());
    for change in [
        ConnectorSourceChange::Unbind(binding(fixture.channel.clone())),
        ConnectorSourceChange::Bind(binding(moved.clone())),
    ] {
        fixture
            .store
            .mutate_board(BOARD, &fixture.manager, BoardAction::SetConnectorSource(change))
            .await?;
    }
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await?
            .channel(),
        &fixture.channel
    );
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, absent_thread)
            .await?
            .channel(),
        &moved
    );
    let mut request = fixture.import_request("moved");
    request.external_thread = absent_thread;
    request.origin.as_mut().unwrap().thread = absent_thread.into();
    assert!(
        fixture
            .store
            .import_admitted_slack_root(BOARD, &fixture.connector, &stale, request)
            .await
            .is_err()
    );
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::Revoke {
                grant_id: "connector".into(),
            },
        )
        .await?;
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await
            .is_err()
    );
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, absent_thread)
            .await?
            .channel(),
        &moved
    );
    Ok(())
}

#[tokio::test]
async fn occupied_or_mismatched_roots_never_use_the_absent_source_binding() -> anyhow::Result<()> {
    let discovery = Fixture::start().await?;
    let thread = discovery.root_location().await?;
    for native_root in [false, true] {
        let fixture = Fixture::start().await?;
        fixture.bind().await?;
        if native_root {
            fixture
                .store
                .write_vercel_message(
                    BOARD,
                    &fixture.manager,
                    &thread,
                    None,
                    ThreadAction::Post {
                        channel: CHANNEL.into(),
                        content: Content::default(),
                        labels: Default::default(),
                    },
                )
                .await?;
        } else {
            let mut request = fixture.import_request("mismatch");
            request.origin.as_mut().unwrap().channel = "support:OTHER".into();
            fixture
                .store
                .import_slack_root(BOARD, &fixture.connector, request)
                .await?;
        }
        assert!(
            fixture
                .store
                .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
                .await
                .is_err()
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_corrupt_authoritative_location_propagates_unavailability() -> anyhow::Result<()> {
    let discovery = Fixture::start().await?;
    let thread = discovery.root_location().await?;
    let fixture = Fixture::start().await?;
    fixture.bind().await?;
    fixture
        .broker
        .jetstream()
        .await
        .publish(
            format!("trogonai.board.v1.events.{BOARD}.issue_home.{thread}"),
            "{invalid".into(),
        )
        .await?
        .await?;
    let unavailable = fixture
        .store
        .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
        .await
        .err()
        .unwrap();
    assert!(unavailable.downcast_ref::<AccessError>().is_none());
    let authoritative = fixture.store.thread_state(BOARD, &thread).await.unwrap_err();
    assert_eq!(
        unavailable.root_cause().to_string(),
        authoritative.root_cause().to_string()
    );
    Ok(())
}

#[tokio::test]
async fn an_admitted_import_rechecks_identity_location_and_current_source_rights() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.bind().await?;
    let admission = fixture
        .store
        .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
        .await?;
    assert!(
        fixture
            .store
            .import_admitted_slack_root(
                "brd-01jd0000000000000000000001",
                &fixture.connector,
                &admission,
                fixture.import_request("guarded")
            )
            .await
            .is_err()
    );
    let mut other = fixture.connector.clone();
    other.access.principal = Principal::Workload("other".to_owned().try_into()?);
    assert!(
        fixture
            .store
            .import_admitted_slack_root(BOARD, &other, &admission, fixture.import_request("guarded"))
            .await
            .is_err()
    );
    let mut narrowed = fixture.connector.clone();
    narrowed.access.role_cap.remove(&Permission::Post);
    assert!(
        fixture
            .store
            .import_admitted_slack_root(BOARD, &narrowed, &admission, fixture.import_request("guarded"))
            .await
            .is_err()
    );
    let wrong: ChannelPath = "support/other".parse()?;
    let mut request = fixture.import_request("guarded");
    request.channel = &wrong;
    assert!(
        fixture
            .store
            .import_admitted_slack_root(BOARD, &fixture.connector, &admission, request)
            .await
            .is_err()
    );
    for kind in 0..4 {
        let mut request = fixture.import_request("guarded");
        match kind {
            0 => request.key = "other",
            1 => request.external_thread = "support:C0123ABC:other",
            2 => request.origin.as_mut().unwrap().channel = "support:OTHER".into(),
            _ => request.origin = None,
        }
        assert!(
            fixture
                .store
                .import_admitted_slack_root(BOARD, &fixture.connector, &admission, request)
                .await
                .is_err()
        );
    }
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: fixture.channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: false,
            }),
        )
        .await?;
    assert!(
        fixture
            .store
            .import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded"))
            .await
            .is_err()
    );
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: fixture.channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: true,
            }),
        )
        .await?;
    assert!(
        fixture
            .store
            .import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded"))
            .await
            .is_err()
    );
    fixture.bind().await?;
    let receipt = fixture
        .store
        .import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded"))
        .await?;
    let replay = fixture
        .store
        .import_admitted_slack_root(BOARD, &fixture.connector, &admission, fixture.import_request("guarded"))
        .await?;
    assert_eq!(receipt.message_id, replay.message_id);
    assert_eq!(
        fixture
            .store
            .find_slack_root(BOARD, &fixture.connector, EXTERNAL_THREAD, None)
            .await?
            .unwrap()
            .1,
        receipt.message_id
    );
    Ok(())
}

#[tokio::test]
async fn an_exact_manager_binding_admits_only_an_authorized_absent_root() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await
            .is_err()
    );
    fixture.bind().await?;
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await?
            .channel(),
        &fixture.channel
    );
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    assert_eq!(
        reopened
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await?
            .channel(),
        &fixture.channel
    );
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, "support:OTHER", EXTERNAL_THREAD)
            .await
            .is_err()
    );
    assert!(
        fixture
            .store
            .admit_connector_source(
                BOARD,
                &fixture.connector,
                KEY,
                EXTERNAL_CHANNEL,
                "foreign:C0123ABC-other:1730000000.000001"
            )
            .await
            .is_err()
    );
    let mut profiled = fixture.connector.clone();
    profiled.profile = Some("profile".into());
    let mut delegated = fixture.connector.clone();
    delegated.access.delegated_cap = Some(delegated.access.role_cap.clone());
    let mut narrowed = fixture.connector.clone();
    narrowed.access.role_cap.remove(&Permission::Post);
    for denied in [profiled, delegated, narrowed] {
        assert!(
            fixture
                .store
                .admit_connector_source(BOARD, &denied, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
                .await
                .is_err()
        );
    }
    let id = fixture.import().await?;
    let (thread, _) = fixture
        .store
        .find_slack_root(BOARD, &fixture.connector, EXTERNAL_THREAD, None)
        .await?
        .unwrap();
    let author = Caller {
        profile: Some("support:user:U0123ABC".into()),
        ..fixture.connector.clone()
    };
    fixture
        .store
        .write_vercel_message(
            BOARD,
            &author,
            &thread,
            None,
            ThreadAction::Delete { id, if_revision: None },
        )
        .await?;
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn an_existing_authorized_import_retains_its_recorded_channel() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.import().await?;
    let admitted = fixture
        .store
        .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
        .await?;
    assert_eq!(admitted.channel(), &fixture.channel);
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    assert_eq!(
        reopened
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await?
            .channel(),
        &fixture.channel
    );
    let mut narrowed = fixture.connector.clone();
    narrowed.access.role_cap.remove(&Permission::Post);
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &narrowed, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await
            .is_err()
    );
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::SetConnectorSync(ConnectorSyncGrant {
                channel: fixture.channel.clone(),
                workload_id: "connector".to_owned().try_into()?,
                key: KEY.into(),
                enabled: false,
            }),
        )
        .await?;
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, EXTERNAL_CHANNEL, EXTERNAL_THREAD)
            .await
            .is_err()
    );
    Ok(())
}

use board_domain::thread::{ConnectorActor, ConnectorActorKind, ConnectorOrigin};
use board_runtime::{
    connector_change::{ConnectorChangeInput, ConnectorMutationInput, ConnectorTargetInput},
    connector_import::ConnectorPostInput,
    pull_watchers::{InboxAck, InboxDisposition, InboxLease, InboxPushInput, SyncRegistration},
};
use std::collections::BTreeMap;

impl Fixture {
    async fn register_generic(&self) -> anyhow::Result<()> {
        self.store
            .pull_watchers()
            .await?
            .register_with_sync(
                BOARD,
                &self.connector.access,
                Default::default(),
                0,
                None,
                vec![SyncRegistration {
                    key: KEY.into(),
                    platform: "generic-provider".into(),
                }],
            )
            .await?;
        Ok(())
    }

    async fn bind_source(&self, source: &str, channel: &ChannelPath) -> anyhow::Result<()> {
        let key: ConnectorKey = KEY.to_owned().try_into()?;
        let source = ExternalChannel::new(&key, source.to_owned())?;
        self.store
            .mutate_board(
                BOARD,
                &self.manager,
                BoardAction::SetConnectorSource(ConnectorSourceChange::Bind(ConnectorSourceBinding::new(
                    channel.clone(),
                    "connector".to_owned().try_into()?,
                    source,
                ))),
            )
            .await?;
        Ok(())
    }

    fn generic_post<'a>(&'a self, thread: Option<&str>, id: Option<&'a str>) -> ConnectorPostInput<'a> {
        let profile = ConnectorActor {
            handle: "provider".into(),
            kind: ConnectorActorKind::Person.into(),
            profile: ActorProfile {
                name: "Generic provider author".into(),
                avatar: None,
                workflow_repository: None,
                workflow_repository_id: None,
            }
            .into(),
        };
        ConnectorPostInput {
            channel: &self.channel,
            key: KEY,
            from: thread.map(|_| KEY),
            id,
            author: "support:user:external",
            display: profile,
            content: Content {
                markdown: "Generic source intake".into(),
                ..Default::default()
            },
            labels: Default::default(),
            no_sync: true,
            origin: thread.map(|thread| ConnectorOrigin {
                channel: None,
                thread: thread.into(),
                message: "opaque-message/1".into(),
                subthread: None,
                context: None,
            }),
            mentioned: Default::default(),
            attachments: vec![],
            links: vec![],
            reply_to: None,
            after: None,
        }
    }

    async fn queued(&self, channel: &str, thread: &str) -> anyhow::Result<board_runtime::pull_watchers::InboxMatch> {
        self.register_generic().await?;
        let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
        let queue = self.store.pull_watchers().await?;
        queue.push_inbox(BOARD, &self.connector.access.principal, KEY, vec![InboxPushInput { platform_id: "opaque-intake".into(), channel: channel.into(), thread: thread.into(), event: serde_json::json!({ "kind": "message", "channel": channel, "thread": thread, "subthread": null, "message": "opaque-message/1", "isRoot": true, "text": "Provider source", "context": null, "author": {"id": "support:user:external", "handle": "provider", "name": "Provider", "avatar": null, "isBot": false} }), raw_json: None }], now).await?;
        Ok(queue
            .pull_inbox(BOARD, &self.connector.access.principal, KEY, 1, now)
            .await?
            .remove(0))
    }
}

#[tokio::test]
async fn generic_source_bindings_treat_provider_targets_as_exact_opaque_literals() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.register_generic().await?;
    let source = "support:room: opaque */../literal";
    fixture.bind_source(source, &fixture.channel).await?;
    let target = "support:unrelated-thread-42";
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, source, target)
            .await?
            .channel(),
        &fixture.channel
    );
    assert!(
        fixture
            .store
            .admit_connector_source(
                BOARD,
                &fixture.connector,
                KEY,
                "support:room: opaque other/../literal",
                target
            )
            .await
            .is_err()
    );
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, "other", source, "other:thread")
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn existing_generic_origins_without_channel_use_their_authoritative_native_location() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture.register_generic().await?;
    let thread = "support:unrelated-thread-42";
    let root = fixture
        .store
        .import_connector_root(
            BOARD,
            &fixture.connector,
            fixture.generic_post(Some(thread), Some("generic-source")),
        )
        .await?;
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, "support:unrelated-room", thread)
            .await?
            .channel(),
        &fixture.channel
    );
    let other: ChannelPath = "support/other".parse()?;
    for action in [
        BoardAction::CreateChannel { path: other.clone() },
        BoardAction::Grant(Grant {
            id: "other-manager".into(),
            pattern: ChannelPattern::Exact(other.clone()),
            grantee: Grantee::Individual(fixture.manager.access.principal.clone()),
            permissions: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
        }),
        BoardAction::Grant(Grant {
            id: "other-connector".into(),
            pattern: ChannelPattern::Exact(other.clone()),
            grantee: Grantee::Individual(fixture.connector.access.principal.clone()),
            permissions: BTreeSet::from([Permission::Read, Permission::Post]),
        }),
        BoardAction::SetConnectorSync(ConnectorSyncGrant {
            channel: other.clone(),
            workload_id: "connector".to_owned().try_into()?,
            key: KEY.into(),
            enabled: true,
        }),
    ] {
        fixture.store.mutate_board(BOARD, &fixture.manager, action).await?;
    }
    fixture.bind_source("support:unrelated-room", &other).await?;
    assert_eq!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, "support:unrelated-room", thread)
            .await?
            .channel(),
        &fixture.channel
    );
    fixture
        .store
        .mutate_board(
            BOARD,
            &fixture.manager,
            BoardAction::Revoke {
                grant_id: "connector".into(),
            },
        )
        .await?;
    assert!(
        fixture
            .store
            .admit_connector_source(BOARD, &fixture.connector, KEY, "support:unrelated-room", thread)
            .await
            .is_err()
    );
    assert_eq!(
        fixture
            .store
            .admit_connector_source(
                BOARD,
                &fixture.connector,
                KEY,
                "support:unrelated-room",
                "support:new-other-thread"
            )
            .await?
            .channel(),
        &other
    );
    assert_eq!(
        fixture
            .store
            .thread_state(BOARD, &root.thread_id)
            .await?
            .channel
            .as_deref(),
        Some(CHANNEL)
    );
    Ok(())
}

#[tokio::test]
async fn generic_intake_keeps_null_callback_origins_and_refuses_settled_continuations() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let source = "support:source-room";
    let thread = "support:independent-thread";
    fixture.bind_source(source, &fixture.channel).await?;
    let item = fixture.queued(source, thread).await?;
    let intake = fixture
        .store
        .admit_connector_intake(
            BOARD,
            &fixture.connector,
            KEY,
            InboxLease {
                id: &item.event.id,
                lease: &item.lease,
            },
        )
        .await?;
    let callback = fixture
        .store
        .import_admitted_connector_root(
            BOARD,
            &fixture.connector,
            &intake,
            fixture.generic_post(None, Some("null-callback")),
        )
        .await?;
    let state = fixture.store.thread_state(BOARD, &callback.thread_id).await?;
    assert!(state.root().unwrap().sync_import.as_option().unwrap().origin.is_unset());
    assert!(state.root().unwrap().sync_import.as_option().unwrap().from.is_unset());
    fixture
        .store
        .pull_watchers()
        .await?
        .ack_inbox(
            BOARD,
            &fixture.connector.access.principal,
            KEY,
            InboxAck {
                id: &item.event.id,
                lease: &item.lease,
                disposition: InboxDisposition::Complete,
            },
            u64::try_from(chrono::Utc::now().timestamp_millis())?,
        )
        .await?;
    assert!(
        fixture
            .store
            .import_admitted_connector_root(
                BOARD,
                &fixture.connector,
                &intake,
                fixture.generic_post(None, Some("after-ack"))
            )
            .await
            .is_err()
    );
    let change = ConnectorChangeInput {
        source_context: None,

        key: KEY,
        from: None,
        author: "support:user:external",
        display: fixture.generic_post(None, None).display,
        target: ConnectorTargetInput::Message(&callback.message_id),
        change: ConnectorMutationInput::Delete { revision: None },
    };
    assert!(
        fixture
            .store
            .change_admitted_connector_message(BOARD, &fixture.connector, &intake, change)
            .await
            .is_err()
    );
    assert!(
        !fixture
            .store
            .thread_state(BOARD, &callback.thread_id)
            .await?
            .root()
            .unwrap()
            .is_deleted()
    );
    Ok(())
}

#[tokio::test]
async fn generic_intake_materializes_a_first_root_and_reply_on_one_current_lease() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let source = "support:source-room";
    let thread = "support:independent-thread";
    fixture.bind_source(source, &fixture.channel).await?;
    let item = fixture.queued(source, thread).await?;
    let intake = fixture
        .store
        .admit_connector_intake(
            BOARD,
            &fixture.connector,
            KEY,
            InboxLease {
                id: &item.event.id,
                lease: &item.lease,
            },
        )
        .await?;
    let root = fixture
        .store
        .import_admitted_connector_root(
            BOARD,
            &fixture.connector,
            &intake,
            fixture.generic_post(Some(thread), Some("fetched-root")),
        )
        .await?;
    let mut reply = fixture.generic_post(Some(thread), Some("first-reply"));
    reply.origin = Some(ConnectorOrigin {
        channel: None,
        thread: thread.into(),
        message: "opaque-message/2".into(),
        subthread: None,
        context: None,
    });
    let reply = fixture
        .store
        .import_admitted_connector_reply(BOARD, &fixture.connector, &intake, &root.thread_id, reply)
        .await?;
    assert_ne!(root.message_id, reply.message_id);
    assert_eq!(
        fixture
            .store
            .thread_state(BOARD, &root.thread_id)
            .await?
            .message_order
            .len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn generic_intake_keeps_callback_identity_and_rejects_foreign_source_and_capabilities() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let source = "support:source-room";
    let thread = "support:independent-thread";
    fixture.bind_source(source, &fixture.channel).await?;
    let item = fixture.queued(source, thread).await?;
    assert!(
        fixture
            .store
            .admit_connector_intake(
                BOARD,
                &fixture.connector,
                KEY,
                InboxLease {
                    id: &item.event.id,
                    lease: "wrong-lease"
                }
            )
            .await
            .is_err()
    );
    let intake = fixture
        .store
        .admit_connector_intake(
            BOARD,
            &fixture.connector,
            KEY,
            InboxLease {
                id: &item.event.id,
                lease: &item.lease,
            },
        )
        .await?;
    let mut forged = fixture.generic_post(Some("support:another-thread"), Some("forged-origin"));
    assert!(
        fixture
            .store
            .import_admitted_connector_root(BOARD, &fixture.connector, &intake, forged)
            .await
            .is_err()
    );
    forged = fixture.generic_post(Some(thread), Some("forged-channel"));
    forged.origin = Some(ConnectorOrigin {
        channel: Some("support:another-source".into()),
        thread: thread.into(),
        message: "message".into(),
        subthread: None,
        context: None,
    });
    assert!(
        fixture
            .store
            .import_admitted_connector_root(BOARD, &fixture.connector, &intake, forged)
            .await
            .is_err()
    );
    let mut delegated = fixture.connector.clone();
    delegated.access.delegated_cap = Some(delegated.access.role_cap.clone());
    assert!(
        fixture
            .store
            .import_admitted_connector_root(
                BOARD,
                &delegated,
                &intake,
                fixture.generic_post(None, Some("delegated"))
            )
            .await
            .is_err()
    );
    let mut callback = fixture.generic_post(None, Some("callback-with-from"));
    callback.from = Some(KEY);
    callback.author = "support:user:callback-author";
    let root = fixture
        .store
        .import_admitted_connector_root(BOARD, &fixture.connector, &intake, callback)
        .await?;
    let state = fixture.store.thread_state(BOARD, &root.thread_id).await?;
    let message = state.root().unwrap();
    assert_eq!(message.author, "connector+support:user:callback-author");
    assert!(message.sync_import.as_option().unwrap().origin.is_unset());
    assert_eq!(
        message
            .sync_import
            .as_option()
            .unwrap()
            .from
            .as_option()
            .unwrap()
            .value
            .as_str(),
        KEY
    );
    let mutation = ConnectorChangeInput {
        source_context: None,

        key: KEY,
        from: Some(KEY),
        author: "support:user:callback-author",
        display: fixture.generic_post(None, None).display,
        target: ConnectorTargetInput::Message(&root.message_id),
        change: ConnectorMutationInput::Edit {
            content: Content {
                markdown: "Live callback edit".into(),
                ..Default::default()
            },
            revision: None,
            mentioned: Default::default(),
        },
    };
    assert_eq!(
        fixture
            .store
            .change_admitted_connector_message(BOARD, &fixture.connector, &intake, mutation)
            .await?,
        Some(root.message_id.clone())
    );
    for _ in 0..2 {
        let labels = ConnectorChangeInput {
            source_context: None,

            key: KEY,
            from: None,
            author: "support:user:callback-author",
            display: fixture.generic_post(None, None).display,
            target: ConnectorTargetInput::Message(&root.message_id),
            change: ConnectorMutationInput::Labels {
                changes: BTreeMap::from([("provider".into(), Some("checked".into()))]),
                expected: Default::default(),
            },
        };
        assert_eq!(
            fixture
                .store
                .change_admitted_connector_message(BOARD, &fixture.connector, &intake, labels)
                .await?,
            Some(root.message_id.clone())
        );
    }
    let native = fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            "thr-01jd0000000000000000000002",
            None,
            ThreadAction::Post {
                channel: fixture.channel.as_str().into(),
                content: Content {
                    markdown: "Native callback destination".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await?;
    let mut reply = fixture.generic_post(None, Some("native-callback-reply"));
    reply.from = Some(KEY);
    reply.author = "support:user:reply-author";
    let reply = fixture
        .store
        .import_admitted_connector_reply(BOARD, &fixture.connector, &intake, &native.thread_id, reply)
        .await?;
    let state = fixture.store.thread_state(BOARD, &native.thread_id).await?;
    assert_eq!(
        state.message(&reply.message_id).unwrap().author,
        "connector+support:user:reply-author"
    );
    assert!(
        state
            .message(&reply.message_id)
            .unwrap()
            .sync_import
            .as_option()
            .unwrap()
            .origin
            .is_unset()
    );
    fixture
        .store
        .pull_watchers()
        .await?
        .ack_inbox(
            BOARD,
            &fixture.connector.access.principal,
            KEY,
            InboxAck {
                id: &item.event.id,
                lease: &item.lease,
                disposition: InboxDisposition::Complete,
            },
            u64::try_from(chrono::Utc::now().timestamp_millis())?,
        )
        .await?;
    let mut replay = fixture.generic_post(None, Some("callback-with-from"));
    replay.from = Some(KEY);
    replay.author = "support:user:callback-author";
    assert!(
        fixture
            .store
            .import_admitted_connector_root(BOARD, &fixture.connector, &intake, replay)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn generic_sync_registration_matches_only_current_keys_after_activation() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let queue = fixture.store.pull_watchers().await?;
    let registration = queue
        .register_with_sync(
            BOARD,
            &fixture.connector.access,
            Default::default(),
            10,
            None,
            vec![SyncRegistration {
                key: KEY.into(),
                platform: "generic-provider".into(),
            }],
        )
        .await?;
    assert!(!registration.accepts_sync(KEY, 10));
    assert!(!registration.accepts_sync("unregistered", 11));
    assert!(
        registration.accepts_sync(KEY, 11),
        "generic registered platforms must accept live sync events"
    );
    let other = Principal::Workload("other-owner".to_owned().try_into()?);
    assert!(queue.snapshot(BOARD, &other).await?.registration().is_none());
    let replacement = queue
        .register_with_sync(
            BOARD,
            &fixture.connector.access,
            Default::default(),
            20,
            None,
            vec![SyncRegistration {
                key: "replacement".into(),
                platform: "another-provider".into(),
            }],
        )
        .await?;
    assert!(!replacement.accepts_sync(KEY, 21));
    assert!(!replacement.accepts_sync("replacement", 20));
    assert!(replacement.accepts_sync("replacement", 21));
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let queue = reopened.pull_watchers().await?;
    let snapshot = queue.snapshot(BOARD, &fixture.connector.access.principal).await?;
    let current = snapshot.registration().unwrap();
    assert!(!current.accepts_sync(KEY, 21));
    assert!(current.accepts_sync("replacement", 21));
    Ok(())
}

#[tokio::test]
async fn generic_native_message_callbacks_require_the_live_source_lease_through_completion() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let source = "support:callback-source";
    fixture.bind_source(source, &fixture.channel).await?;
    let item = fixture.queued(source, "support:callback-thread").await?;
    let intake = fixture
        .store
        .admit_connector_intake(
            BOARD,
            &fixture.connector,
            KEY,
            InboxLease {
                id: &item.event.id,
                lease: &item.lease,
            },
        )
        .await?;
    let native = fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            "thr-01jd0000000000000000000002",
            None,
            ThreadAction::Post {
                channel: fixture.channel.as_str().into(),
                content: Content {
                    markdown: "Native message for callback".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await?;
    let native_labels = || ConnectorChangeInput {
        source_context: None,

        key: KEY,
        from: None,
        author: "support:user:callback-author",
        display: fixture.generic_post(None, None).display,
        target: ConnectorTargetInput::Message(&native.message_id),
        change: ConnectorMutationInput::Labels {
            changes: BTreeMap::from([("callback".into(), Some("active".into()))]),
            expected: Default::default(),
        },
    };
    assert_eq!(
        fixture
            .store
            .change_admitted_connector_message(BOARD, &fixture.connector, &intake, native_labels())
            .await?,
        Some(native.message_id.clone())
    );
    assert_eq!(
        fixture
            .store
            .thread_state(BOARD, &native.thread_id)
            .await?
            .root()
            .unwrap()
            .author,
        "manager"
    );
    fixture
        .store
        .pull_watchers()
        .await?
        .ack_inbox(
            BOARD,
            &fixture.connector.access.principal,
            KEY,
            InboxAck {
                id: &item.event.id,
                lease: &item.lease,
                disposition: InboxDisposition::Complete,
            },
            u64::try_from(chrono::Utc::now().timestamp_millis())?,
        )
        .await?;
    assert!(
        fixture
            .store
            .change_admitted_connector_message(BOARD, &fixture.connector, &intake, native_labels())
            .await
            .is_err()
    );
    Ok(())
}
