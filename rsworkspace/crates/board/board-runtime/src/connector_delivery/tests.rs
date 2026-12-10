use std::collections::BTreeSet;

use anyhow::Result;
use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    thread::{Content, ThreadAction, ThreadError},
};

use super::{
    ConnectorCopyInput, ConnectorDeliveryError, ConnectorFilesInput, ConnectorReceiptInput, ConnectorSyncCause,
    ConnectorTargetKind,
};
use crate::{
    Store, access::Caller, connector_claims::commit_pause_test_hook, lookup_index::connector_locations::Location,
    pull_watchers::SyncRegistration, test_support::Server,
};

const BOARD: &str = "brd-01jd0000000000000000000000";
const KEY: &str = "delivery";
const TARGET: &str = "delivery:destination";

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
    _server: Server,
    store: Store,
    manager: Caller,
    connector: Caller,
    channel: ChannelPath,
}

impl Fixture {
    async fn start() -> Result<Self> {
        Self::start_on("fixture").await
    }

    /// Registers the connector's sync key under `platform`.
    async fn start_on(platform: &str) -> Result<Self> {
        let server = Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let manager = caller(Principal::Person("manager".to_owned().try_into()?));
        let connector = caller(Principal::Workload("connector".to_owned().try_into()?));
        let channel: ChannelPath = "support/delivery".parse()?;
        for action in [
            BoardAction::Create {
                name: "Connector delivery".into(),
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
                    platform: platform.into(),
                }],
            )
            .await?;
        Ok(Self {
            _server: server,
            store,
            manager,
            connector,
            channel,
        })
    }

    /// A native root attached to the channel target, ready for message receipts.
    async fn attached_root(&self, root: &str) -> Result<()> {
        Box::pin(self.store.write_message(
            BOARD,
            &self.manager,
            root,
            None,
            ThreadAction::Post {
                channel: self.channel.as_str().into(),
                content: Content {
                    markdown: "native root".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        ))
        .await?;
        self.attach_target(root, TARGET).await
    }

    async fn attach_target(&self, root: &str, target: &str) -> Result<()> {
        Box::pin(self.store.record_connector_receipt(
            BOARD,
            &self.connector,
            ConnectorReceiptInput::Thread {
                message: root.into(),
                target: target.into(),
                target_kind: ConnectorTargetKind::Channel,
                cause: ConnectorSyncCause::Config,
            },
        ))
        .await?;
        Ok(())
    }

    async fn reply(&self, root: &str, native: &str) -> Result<()> {
        Box::pin(self.store.write_message(
            BOARD,
            &self.manager,
            root,
            None,
            ThreadAction::Reply {
                id: native.into(),
                after: None,
                reply_to: None,
                no_sync: None,
                content: Content {
                    markdown: "native reply".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        ))
        .await?;
        Ok(())
    }

    async fn deliver(&self, root: &str, thread: &str, message: &str) -> Result<()> {
        self.deliver_to(root, TARGET, thread, message).await
    }

    async fn deliver_to(&self, root: &str, target: &str, thread: &str, message: &str) -> Result<()> {
        Box::pin(self.store.record_connector_receipt(
            BOARD,
            &self.connector,
            ConnectorReceiptInput::Message {
                message: root.into(),
                target: target.into(),
                external: ConnectorCopyInput {
                    thread: thread.into(),
                    message: message.into(),
                },
                files: ConnectorFilesInput::Unspecified,
            },
        ))
        .await?;
        Ok(())
    }

    /// Delivers `paused` for `root`, but lands `concurrent` for the same root after the first attempt
    /// reserved its locations and before it appends, so that attempt hits a revision conflict.
    async fn deliver_racing(&self, root: &str, paused: (&str, &str), concurrent: (&str, &str)) -> Result<Result<()>> {
        let pause = commit_pause_test_hook::arm(root);
        let (raced, landed) = tokio::join!(self.deliver(root, paused.0, paused.1), async {
            pause.reached.notified().await;
            let landed = self.deliver(root, concurrent.0, concurrent.1).await;
            pause.resume.notify_one();
            landed
        });
        landed?;
        Ok(raced)
    }

    async fn holder(&self, location: Location<'_>) -> Result<Option<String>> {
        let identity = serde_json::to_string(&("connector-location", self.connector.actor().as_str(), &location))?;
        self.store
            .reservation_holder(BOARD, &identity, || async { Ok(None) })
            .await
    }
}

fn already_synced(result: Result<()>) -> bool {
    matches!(
        result
            .err()
            .as_ref()
            .and_then(|error| error.downcast_ref::<ConnectorDeliveryError>()),
        Some(ConnectorDeliveryError::AlreadySynced)
    )
}

/// The decider refuses a second, different copy of one message for one target.
fn refused_copy(result: Result<()>) -> bool {
    result.err().is_some_and(|error| {
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::KeyConflict)))
            || matches!(
                error.downcast_ref::<ConnectorDeliveryError>(),
                Some(ConnectorDeliveryError::AlreadySynced)
            )
    })
}

#[tokio::test]
async fn a_receipt_refused_after_a_revision_conflict_gives_back_the_locations_it_reserved() -> Result<()> {
    let fixture = Fixture::start().await?;
    let root = "thr-01jd0000000000000000000010";
    let other = "thr-01jd0000000000000000000011";
    fixture.attached_root(root).await?;
    fixture.attached_root(other).await?;
    let refused_thread = "delivery:destination:refused";

    // A different copy of the same message lands first, so the retry is refused as already synced.
    let raced = fixture
        .deliver_racing(
            root,
            (refused_thread, "copy-refused"),
            ("delivery:destination:landed", "copy-landed"),
        )
        .await?;
    assert!(refused_copy(raced), "the retry finds another copy recorded");
    assert_eq!(fixture.holder(Location::Thread(refused_thread)).await?, None);
    assert_eq!(
        fixture
            .holder(Location::Message(refused_thread, "copy-refused"))
            .await?,
        None
    );

    fixture
        .deliver(other, refused_thread, "copy-other")
        .await
        .expect("another root can claim the external thread the refused receipt reserved");
    Ok(())
}

#[tokio::test]
async fn a_receipt_refused_after_a_landed_copy_keeps_the_locations_that_copy_relies_on() -> Result<()> {
    let fixture = Fixture::start().await?;
    let root = "thr-01jd0000000000000000000012";
    let other = "thr-01jd0000000000000000000013";
    fixture.attached_root(root).await?;
    fixture.attached_root(other).await?;
    let shared_thread = "delivery:destination:shared";

    // The landed copy shares the external thread the paused attempt reserved first, and finds that
    // reservation held because both belong to the same root.
    let raced = fixture
        .deliver_racing(root, (shared_thread, "copy-refused"), (shared_thread, "copy-landed"))
        .await?;
    assert!(refused_copy(raced), "the retry finds another copy recorded");
    assert_eq!(
        fixture.holder(Location::Thread(shared_thread)).await?.as_deref(),
        Some(root),
        "the external thread stays with the root whose copy landed in it"
    );
    assert_eq!(
        fixture.holder(Location::Message(shared_thread, "copy-refused")).await?,
        None,
        "the copy that never landed gives back its message"
    );
    assert!(already_synced(
        fixture.deliver(other, shared_thread, "copy-other").await
    ));
    Ok(())
}

#[tokio::test]
async fn deleting_a_message_releases_its_unlanded_receipt_locations() -> Result<()> {
    let fixture = Fixture::start().await?;
    let root = "thr-01jd0000000000000000000022";
    let external = "delivery:destination:deleted";
    fixture.attached_root(root).await?;
    let native = "msg-01jd0000000000000000000022";
    fixture.reply(root, native).await?;
    let pause = commit_pause_test_hook::arm(root);
    let (receipt, deleted) = tokio::join!(fixture.deliver(native, external, "copy"), async {
        pause.reached.notified().await;
        let result = Box::pin(fixture.store.write_message(
            BOARD,
            &fixture.manager,
            root,
            None,
            ThreadAction::Delete {
                id: native.into(),
                if_revision: None,
            },
        ))
        .await;
        pause.resume.notify_one();
        result
    });
    deleted?;
    let error = receipt.unwrap_err();
    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::NoMessage))),
        "{error:#}"
    );
    assert_eq!(fixture.holder(Location::Thread(external)).await?, None);
    assert_eq!(fixture.holder(Location::Message(external, "copy")).await?, None);
    Ok(())
}

#[tokio::test]
async fn another_pending_receipt_keeps_its_shared_reservation() -> Result<()> {
    let fixture = Fixture::start().await?;
    let root = "thr-01jd0000000000000000000023";
    let external = "delivery:destination:pending";
    fixture.attached_root(root).await?;
    let other_target = "delivery:secondary";
    fixture.attach_target(root, other_target).await?;
    let native = "msg-01jd0000000000000000000023";
    fixture.reply(root, native).await?;
    let first = commit_pause_test_hook::arm(root);
    let mut a = Box::pin(fixture.deliver(root, external, "copy"));
    tokio::select! { () = first.reached.notified() => {}, result = &mut a => panic!("unexpected receipt {result:?}") }
    fixture.deliver(root, "delivery:destination:winner", "winner").await?;
    let second = commit_pause_test_hook::arm(root);
    let mut b = Box::pin(fixture.deliver_to(native, other_target, external, "reply-copy"));
    tokio::select! { () = second.reached.notified() => {}, result = &mut b => panic!("unexpected receipt {result:?}") }
    first.resume.notify_one();
    assert!(refused_copy(a.await));
    assert_eq!(fixture.holder(Location::Thread(external)).await?.as_deref(), Some(root));
    second.resume.notify_one();
    b.await?;
    Ok(())
}

#[tokio::test]
async fn a_slack_copy_with_a_malformed_timestamp_is_refused_without_blocking_the_corrected_one() -> Result<()> {
    let fixture = Fixture::start_on("slack").await?;
    let root = "thr-01jd0000000000000000000014";
    fixture.attached_root(root).await?;
    let thread = "delivery:destination:1730000000.000001";

    let malformed = fixture.deliver(root, thread, "not-a-ts").await;
    assert!(
        matches!(
            malformed
                .err()
                .as_ref()
                .and_then(|error| error.downcast_ref::<ConnectorDeliveryError>()),
            Some(ConnectorDeliveryError::Invalid)
        ),
        "a Slack copy must carry a Slack message timestamp"
    );
    assert_eq!(fixture.holder(Location::Message(thread, "not-a-ts")).await?, None);

    fixture
        .deliver(root, thread, "1730000000.000002")
        .await
        .expect("the corrected timestamp records the copy");
    Ok(())
}
