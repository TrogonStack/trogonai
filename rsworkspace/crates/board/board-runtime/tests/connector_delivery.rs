#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    thread::{ActorProfile, ConnectorActorInput, ConnectorActorKind, ConnectorOriginInput, Content, ThreadAction},
};
use board_runtime::{
    Store,
    access::Caller,
    connector_delivery::{
        ConnectorAttachmentOutcome, ConnectorCopyInput, ConnectorDeliveryError, ConnectorFilesInput,
        ConnectorReceiptInput, ConnectorSyncCause, ConnectorTargetKind,
    },
    connector_import::ConnectorPostInput,
    pull_watchers::SyncRegistration,
    test_support::Server,
};
use ulid::Ulid;

const BOARD: &str = "brd-01jd0000000000000000000000";
const KEY: &str = "delivery";

fn caller(principal: Principal) -> Caller {
    Caller {
        can_create_board: matches!(principal, Principal::Person(_)),
        credential_until: None,
        profile: None,
        profile_details: None,
        access: AccessContext {
            principal,
            github: None,
            groups: BTreeSet::new(),
            delegated_cap: None,
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
        },
    }
}

struct Fixture {
    broker: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
    channel: ChannelPath,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        let broker = Server::start().await;
        let store = Store::open(broker.jetstream().await).await?;
        let manager = caller(Principal::Person("manager".to_owned().try_into()?));
        let connector = caller(Principal::Workload("connector".to_owned().try_into()?));
        let channel: ChannelPath = "support/delivery".parse()?;
        for action in [
            BoardAction::Create {
                name: "Generic delivery ledger".into(),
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
                    platform: "fixture".into(),
                }],
            )
            .await?;
        Ok(Self {
            broker,
            store,
            manager,
            connector,
            channel,
        })
    }

    async fn imported(&self) -> anyhow::Result<String> {
        self.imported_at("delivery:room:root", None, "delivery-root").await
    }

    async fn imported_at(&self, thread: &str, subthread: Option<&str>, id: &str) -> anyhow::Result<String> {
        let imported = self
            .store
            .import_connector_root(
                BOARD,
                &self.connector,
                ConnectorPostInput {
                    channel: &self.channel,
                    key: KEY,
                    from: Some(KEY),
                    id: Some(id),
                    author: "delivery:user:alice",
                    display: ConnectorActorInput {
                        handle: "alice".into(),
                        kind: ConnectorActorKind::Person,
                        profile: ActorProfile {
                            name: "Alice".into(),
                            avatar: None,
                            workflow_repository: None,
                            workflow_repository_id: None,
                        },
                    }
                    .try_into()?,
                    content: Content {
                        markdown: "external root".into(),
                        ..Default::default()
                    },
                    labels: BTreeMap::new(),
                    no_sync: false,
                    origin: Some(
                        ConnectorOriginInput {
                            channel: Some("delivery:room".into()),
                            thread: thread.into(),
                            message: "external/root".into(),
                            subthread: subthread.map(str::to_owned),
                            context: None,
                        }
                        .try_into()?,
                    ),
                    mentioned: BTreeMap::new(),
                    attachments: vec![],
                    links: vec![],
                    reply_to: None,
                    after: None,
                },
            )
            .await?;
        Ok(imported.thread_id)
    }

    async fn native(&self) -> anyhow::Result<String> {
        let id = format!("thr-{}", Ulid::new().to_string().to_ascii_lowercase());
        self.store
            .write_message(
                BOARD,
                &self.manager,
                &id,
                None,
                ThreadAction::Post {
                    channel: self.channel.as_str().into(),
                    content: Content {
                        markdown: "native root".into(),
                        ..Default::default()
                    },
                    labels: BTreeMap::new(),
                },
            )
            .await?;
        Ok(id)
    }

    async fn attach(
        &self,
        root: &str,
        target: &str,
        kind: ConnectorTargetKind,
    ) -> anyhow::Result<ConnectorAttachmentOutcome> {
        Ok(self
            .store
            .record_connector_receipt(
                BOARD,
                &self.connector,
                ConnectorReceiptInput::Thread {
                    message: root.into(),
                    target: target.into(),
                    target_kind: kind,
                    cause: ConnectorSyncCause::Config,
                },
            )
            .await?
            .attached
            .expect("thread receipt reports whether it attached"))
    }
}

#[tokio::test]
async fn generic_delivery_preserves_implicit_origins_all_receipts_and_restart_status() -> anyhow::Result<()> {
    let mut fixture = Fixture::start().await?;
    let root = fixture.imported().await?;
    let source = "delivery:room:root";
    let initial = fixture
        .store
        .connector_thread_link(BOARD, &fixture.connector, &root)
        .await?;
    assert_eq!(initial.root, root);
    assert_eq!(initial.channel, fixture.channel);
    assert_eq!(initial.targets, [source]);
    assert_eq!(initial.external.get(source).map(String::as_str), Some(source));
    let copies = fixture
        .store
        .connector_copies(BOARD, &fixture.connector, std::slice::from_ref(&root))
        .await?;
    assert_eq!(copies[&root][source].message, "external/root");
    let target = "delivery:destination";
    assert_eq!(
        fixture.attach(&root, target, ConnectorTargetKind::Channel).await?,
        ConnectorAttachmentOutcome::Attached
    );
    assert_eq!(
        fixture.attach(&root, target, ConnectorTargetKind::Channel).await?,
        ConnectorAttachmentOutcome::Existing
    );
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Failed {
                message: root.clone(),
                target: target.into(),
                error: "temporary refusal".into(),
            },
        )
        .await?;
    let receipt = ConnectorReceiptInput::Message {
        message: root.clone(),
        target: target.into(),
        external: ConnectorCopyInput {
            thread: "delivery:destination:new-thread".into(),
            message: "posted/root".into(),
        },
        files: ConnectorFilesInput::Unspecified,
    };
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, receipt.clone())
        .await?;
    fixture
        .store
        .record_connector_receipt(BOARD, &fixture.connector, receipt)
        .await?;
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Files {
                message: root.clone(),
                target: target.into(),
                files: ConnectorFilesInput::Refused,
            },
        )
        .await?;
    fixture.broker = fixture.broker.restart().await;
    fixture.store = Store::open(fixture.broker.jetstream().await).await?;
    let stored = fixture
        .store
        .connector_thread_link(BOARD, &fixture.connector, &root)
        .await?;
    assert_eq!(
        stored.external.get(target).map(String::as_str),
        Some("delivery:destination:new-thread")
    );
    let copies = fixture
        .store
        .connector_copies(BOARD, &fixture.connector, std::slice::from_ref(&root))
        .await?;
    assert_eq!(copies[&root][target].thread, "delivery:destination:new-thread");
    assert_eq!(copies[&root][target].message, "posted/root");
    assert_eq!(copies[&root][target].files, Some(None));
    let conflicting = fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Message {
                message: root.clone(),
                target: target.into(),
                external: ConnectorCopyInput {
                    thread: "delivery:destination:new-thread".into(),
                    message: "different-copy".into(),
                },
                files: ConnectorFilesInput::Unspecified,
            },
        )
        .await;
    assert!(conflicting.is_err());
    Ok(())
}

#[tokio::test]
async fn channel_targets_span_roots_but_external_threads_have_one_durable_owner() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let left = fixture.native().await?;
    let right = fixture.native().await?;
    let target = "delivery:destination";
    fixture.attach(&left, target, ConnectorTargetKind::Channel).await?;
    fixture.attach(&right, target, ConnectorTargetKind::Channel).await?;
    let receipt = |message: &str| ConnectorReceiptInput::Message {
        message: message.into(),
        target: target.into(),
        external: ConnectorCopyInput {
            thread: "delivery:destination:unique-thread".into(),
            message: "same-platform-message".into(),
        },
        files: ConnectorFilesInput::Unspecified,
    };
    let (a, b) = tokio::join!(
        fixture
            .store
            .record_connector_receipt(BOARD, &fixture.connector, receipt(&left)),
        fixture
            .store
            .record_connector_receipt(BOARD, &fixture.connector, receipt(&right))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let (winner, loser, error) = if a.is_ok() {
        (&left, &right, b.unwrap_err())
    } else {
        (&right, &left, a.unwrap_err())
    };
    assert!(matches!(
        error.downcast_ref::<ConnectorDeliveryError>(),
        Some(ConnectorDeliveryError::AlreadySynced)
    ));
    fixture
        .store
        .write_message(
            BOARD,
            &fixture.manager,
            winner,
            None,
            ThreadAction::Delete {
                id: winner.clone(),
                if_revision: None,
            },
        )
        .await?;
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    let denied = reopened
        .record_connector_receipt(BOARD, &fixture.connector, receipt(loser))
        .await
        .unwrap_err();
    assert!(matches!(
        denied.downcast_ref::<ConnectorDeliveryError>(),
        Some(ConnectorDeliveryError::AlreadySynced)
    ));
    Ok(())
}

#[tokio::test]
async fn generic_import_cannot_reclaim_an_existing_copy_thread() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let external = "delivery:room:occupied";
    fixture.attach(&root, external, ConnectorTargetKind::Thread).await?;
    let imported = fixture.imported_at(external, None, "occupied-import").await;
    assert!(
        imported.is_err(),
        "an import must not create a second native root for an owned external thread"
    );
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, external, None)
            .await?,
        Some((root.clone(), root))
    );
    Ok(())
}

#[tokio::test]
async fn copy_and_subthread_aliases_resolve_to_the_canonical_native_message() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let target = "delivery:destination";
    let external = "delivery:destination:copied";
    fixture.attach(&root, target, ConnectorTargetKind::Channel).await?;
    fixture
        .store
        .record_connector_receipt(
            BOARD,
            &fixture.connector,
            ConnectorReceiptInput::Message {
                message: root.clone(),
                target: target.into(),
                external: ConnectorCopyInput {
                    thread: external.into(),
                    message: "copied/root".into(),
                },
                files: ConnectorFilesInput::Unspecified,
            },
        )
        .await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(BOARD, &fixture.connector, external, Some("copied/root"))
            .await?,
        Some((root.clone(), root.clone()))
    );
    let imported = fixture
        .imported_at(
            "delivery:room:primary",
            Some("delivery:detached-subthread"),
            "subthread-import",
        )
        .await?;
    assert_eq!(
        fixture
            .store
            .find_connector_root(
                BOARD,
                &fixture.connector,
                "delivery:detached-subthread",
                Some("external/root")
            )
            .await?,
        Some((imported.clone(), imported))
    );
    Ok(())
}

#[tokio::test]
async fn import_and_receipt_share_one_atomic_external_thread_claim() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let root = fixture.native().await?;
    let external = "delivery:room:racing";
    let (imported, attached) = tokio::join!(
        fixture.imported_at(external, None, "racing-import"),
        fixture.attach(&root, external, ConnectorTargetKind::Thread)
    );
    assert_eq!(
        usize::from(imported.is_ok()) + usize::from(attached.is_ok()),
        1,
        "import and receipt must not both own the same external thread"
    );
    let expected = imported.unwrap_or(root);
    let reopened = Store::open(fixture.broker.jetstream().await).await?;
    assert_eq!(
        reopened
            .find_connector_root(BOARD, &fixture.connector, external, None)
            .await?,
        Some((expected.clone(), expected))
    );
    Ok(())
}
