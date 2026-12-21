use std::collections::BTreeSet;

use anyhow::Result;
use board_domain::{
    board::{
        AccessContext, BoardAction, ChannelPath, ChannelPattern, ConnectorSyncGrant, Grant, Grantee, Permission,
        Principal,
    },
    thread::{ActorProfile, ConnectorActor, ConnectorActorKind, ConnectorOrigin, Content, ThreadAction, ThreadError},
};

use super::append_fault_test_hook;
use crate::{
    Store,
    access::Caller,
    connector_claims::commit_pause_test_hook,
    connector_delivery::ConnectorDeliveryError,
    connector_identity::{imported_reply_id, root_id},
    connector_import::ConnectorPostInput,
    lookup_index::connector_locations::Location,
    pull_watchers::SyncRegistration,
    reservation::{Reserved, message_identity},
    test_support::Server,
};

const BOARD: &str = "brd_01jd0000000000000000000000";
const KEY: &str = "journal";
const EXTERNAL_THREAD: &str = "journal:room:root";
const EXTERNAL_REPLY: &str = "external/keyless";
const CONFLICT_THREAD: &str = "journal:room:conflict";
const RETRY_THREAD: &str = "journal:room:retry";
const RELEASE_THREAD: &str = "journal:room:release";
const SHARED_THREAD: &str = "journal:room:shared";

struct Disarm;

impl Drop for Disarm {
    fn drop(&mut self) {
        append_fault_test_hook::set(None);
    }
}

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

fn input<'a>(channel: &'a ChannelPath, id: Option<&'a str>, thread: &str, message: &str) -> ConnectorPostInput<'a> {
    ConnectorPostInput {
        channel,
        key: KEY,
        from: Some(KEY),
        id,
        author: "journal:user:alice",
        display: ConnectorActor {
            handle: "alice".into(),
            kind: ConnectorActorKind::Person.into(),
            profile: ActorProfile {
                name: "Alice".into(),
                avatar: None,
                workflow_repository: None,
                workflow_repository_id: None,
            }
            .into(),
        },
        content: Content {
            markdown: "external message".into(),
            ..Default::default()
        },
        labels: Default::default(),
        no_sync: false,
        origin: Some(ConnectorOrigin {
            channel: Some("journal:room".into()),
            thread: thread.into(),
            message: message.into(),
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

async fn started() -> Result<(Server, Store, Caller, ChannelPath)> {
    let (server, store, _manager, connector, channel) = started_with_manager().await?;
    Ok((server, store, connector, channel))
}

async fn started_with_manager() -> Result<(Server, Store, Caller, Caller, ChannelPath)> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let manager = caller(Principal::Person("manager".to_owned().try_into()?));
    let connector = caller(Principal::Workload("connector".to_owned().try_into()?));
    let channel: ChannelPath = "support/journal".parse()?;
    for action in [
        BoardAction::Create {
            name: "Connector journal".into(),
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
    Ok((server, store, manager, connector, channel))
}

async fn copies_of(store: &Store, root: &str, message: &str) -> Result<usize> {
    let state = store.thread_state(BOARD, root).await?;
    Ok(state
        .messages
        .iter()
        .filter_map(|entry| entry.message.as_option())
        .filter(|landed| {
            landed
                .sync_import
                .as_option()
                .and_then(|metadata| metadata.origin.as_option())
                .is_some_and(|origin| origin.message == message)
        })
        .count())
}

#[test]
fn legacy_connector_retries_rebuild_the_original_thread_and_message_ids() -> Result<()> {
    let board = "brd-01jd0000000000000000000000";
    let connector = caller(Principal::Workload("connector".to_owned().try_into()?));
    let root = root_id(board, &connector, EXTERNAL_THREAD)?;
    assert_eq!(root, "thr-6z3d5a0vhehmqk6d5a9pej6vtq");
    assert_eq!(
        imported_reply_id(board, &connector, &root, EXTERNAL_THREAD, EXTERNAL_REPLY)?,
        "msg-6evc3kwhx1mqhsb280k3nznpxc"
    );
    Ok(())
}

#[tokio::test]
async fn a_keyless_reply_interrupted_after_reserving_imports_once_on_retry() -> Result<()> {
    let (_server, store, connector, channel) = started().await?;
    let root = Box::pin(store.import_connector_root(
        BOARD,
        &connector,
        input(&channel, Some("root"), EXTERNAL_THREAD, "external/root"),
    ))
    .await?
    .thread_id;

    assert!(root.starts_with("thr_"));
    append_fault_test_hook::set(Some(root.clone()));
    let _disarm = Disarm;
    let interrupted = Box::pin(store.import_connector_reply(
        BOARD,
        &connector,
        &root,
        input(&channel, None, EXTERNAL_THREAD, EXTERNAL_REPLY),
    ))
    .await;
    assert!(interrupted.is_err(), "the armed failure interrupts the first attempt");
    // The interrupted attempt claimed the external message before it failed.
    let message = location_identity(&connector, Location::Message(EXTERNAL_THREAD, EXTERNAL_REPLY))?;
    let claimed = store
        .reservation_holder(BOARD, &message)
        .await?
        .expect("the interrupted attempt reserved before it failed");
    assert_eq!(copies_of(&store, &root, EXTERNAL_REPLY).await?, 0);

    let retried = Box::pin(store.import_connector_reply(
        BOARD,
        &connector,
        &root,
        input(&channel, None, EXTERNAL_THREAD, EXTERNAL_REPLY),
    ))
    .await?;
    assert!(retried.message_id.starts_with("msg_"));
    assert_eq!(
        claimed,
        format!("{root}/{}", retried.message_id),
        "the retry claims the external message as the owner the interrupted attempt recorded"
    );
    assert_eq!(copies_of(&store, &root, EXTERNAL_REPLY).await?, 1);

    let duplicate = Box::pin(store.import_connector_reply(
        BOARD,
        &connector,
        &root,
        input(&channel, None, EXTERNAL_THREAD, EXTERNAL_REPLY),
    ))
    .await;
    assert!(duplicate.is_err(), "an imported external message is not imported again");
    assert_eq!(copies_of(&store, &root, EXTERNAL_REPLY).await?, 1);
    Ok(())
}

fn location_identity(caller: &Caller, location: Location<'_>) -> Result<String> {
    Ok(serde_json::to_string(&(
        "connector-location",
        caller.actor().as_str(),
        &location,
    ))?)
}

#[tokio::test]
async fn a_root_refused_for_a_taken_message_gives_back_the_thread_it_reserved() -> Result<()> {
    let (_server, store, connector, channel) = started().await?;
    let thread = "journal:room:refused";
    let message = "external/refused";
    // Another root already holds the external message, but not the external thread around it.
    let blocker = store
        .reserve(
            BOARD,
            &location_identity(&connector, Location::Message(thread, message))?,
            "thr-01jd0000000000000000000001/msg-01jd0000000000000000000001",
        )
        .await?;
    assert!(matches!(blocker, Reserved::Acquired));

    let refused =
        Box::pin(store.import_connector_root(BOARD, &connector, input(&channel, Some("refused"), thread, message)))
            .await;
    assert!(matches!(
        refused
            .expect_err("the external message belongs to another root")
            .downcast_ref::<ConnectorDeliveryError>(),
        Some(ConnectorDeliveryError::AlreadySynced)
    ));
    assert_eq!(
        store
            .reservation_holder(BOARD, &location_identity(&connector, Location::Thread(thread))?)
            .await?,
        None,
        "the refused import gave back the external thread it reserved first"
    );
    Ok(())
}

async fn holder(store: &Store, connector: &Caller, location: Location<'_>) -> Result<Option<String>> {
    store
        .reservation_holder(BOARD, &location_identity(connector, location)?)
        .await
}

#[tokio::test]
async fn a_reply_refused_after_a_revision_conflict_gives_back_the_location_it_reserved() -> Result<()> {
    let (_server, store, manager, connector, channel) = started_with_manager().await?;
    let external = "external/refused-after-conflict";
    let receipt = Box::pin(store.import_connector_root(
        BOARD,
        &connector,
        input(&channel, Some("root"), CONFLICT_THREAD, "external/root"),
    ))
    .await?;
    let root = receipt.thread_id;

    // The import anchors itself after the root message. The first attempt reserves the external
    // message, then a native reply lands before it appends: the append hits a revision conflict and
    // the retry is refused because the root is no longer the last message.
    let pause = commit_pause_test_hook::arm(&root);
    let (refused, native) = tokio::join!(
        Box::pin(store.import_connector_reply(
            BOARD,
            &connector,
            &root,
            ConnectorPostInput {
                after: Some(&receipt.message_id),
                ..input(&channel, None, CONFLICT_THREAD, external)
            },
        )),
        async {
            pause.reached.notified().await;
            let native = Box::pin(store.write_message(
                BOARD,
                &manager,
                &root,
                None,
                ThreadAction::Reply {
                    id: "msg-01jd0000000000000000000003".into(),
                    content: Content {
                        markdown: "native reply".into(),
                        ..Default::default()
                    },
                    labels: Default::default(),
                    no_sync: None,
                    reply_to: None,
                    after: None,
                },
            ))
            .await;
            pause.resume.notify_one();
            native
        }
    );
    native?;
    let refused = refused.expect_err("the retry finds a newer last message");
    assert!(
        refused
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::ReplyConflict))),
        "{refused:?}"
    );

    let location = Location::Message(CONFLICT_THREAD, external);
    assert_eq!(
        holder(&store, &connector, location).await?,
        None,
        "the refused import gave back the external message it reserved before the conflict"
    );
    let other = store
        .reserve(
            BOARD,
            &location_identity(&connector, location)?,
            "thr-01jd0000000000000000000002/msg-01jd0000000000000000000002",
        )
        .await?;
    assert!(
        matches!(other, Reserved::Acquired),
        "another root can claim the external message"
    );
    Ok(())
}

#[tokio::test]
async fn a_reply_refused_by_its_own_landed_retry_keeps_the_location() -> Result<()> {
    let (_server, store, connector, channel) = started().await?;
    let external = "external/landed-by-retry";
    let root = Box::pin(store.import_connector_root(
        BOARD,
        &connector,
        input(&channel, Some("root"), RETRY_THREAD, "external/root"),
    ))
    .await?
    .thread_id;
    let reply_id = imported_reply_id(BOARD, &connector, &root, RETRY_THREAD, external)?;

    // A retry of the same import finds the paused attempt's reservation held and lands first, so the
    // paused attempt is refused on its retry. The landed retry still relies on the reservation.
    let pause = commit_pause_test_hook::arm(&root);
    let (refused, landed) = tokio::join!(
        Box::pin(
            store.import_connector_reply(BOARD, &connector, &root, input(&channel, None, RETRY_THREAD, external),)
        ),
        async {
            pause.reached.notified().await;
            let landed = Box::pin(store.import_connector_reply(
                BOARD,
                &connector,
                &root,
                input(&channel, None, RETRY_THREAD, external),
            ))
            .await;
            pause.resume.notify_one();
            landed
        }
    );
    assert_eq!(landed?.message_id, reply_id);
    assert!(
        refused.is_err(),
        "the paused attempt finds its message already imported"
    );
    assert_eq!(copies_of(&store, &root, external).await?, 1);
    assert_eq!(
        holder(&store, &connector, Location::Message(RETRY_THREAD, external)).await?,
        Some(format!("{root}/{reply_id}")),
        "the location stays with the import that landed"
    );
    Ok(())
}

async fn message_id_holder(store: &Store, id: &str) -> Result<Option<String>> {
    store.reservation_holder(BOARD, &message_identity(id)?).await
}

fn native_reply(id: &str) -> ThreadAction {
    ThreadAction::Reply {
        id: id.into(),
        content: Content {
            markdown: "native reply".into(),
            ..Default::default()
        },
        labels: Default::default(),
        no_sync: None,
        reply_to: None,
        after: None,
    }
}

#[tokio::test]
async fn a_reply_refused_after_a_revision_conflict_gives_back_its_message_id() -> Result<()> {
    let (_server, store, manager, connector, channel) = started_with_manager().await?;
    let external = "external/message-id-released";
    let receipt = Box::pin(store.import_connector_root(
        BOARD,
        &connector,
        input(&channel, Some("root"), RELEASE_THREAD, "external/root"),
    ))
    .await?;
    let root = receipt.thread_id;
    let reply_id = imported_reply_id(BOARD, &connector, &root, RELEASE_THREAD, external)?;

    // The first attempt reserves the reply's message id, then a native reply moves the root past the
    // import's anchor, so the retry is refused before it appends.
    let pause = commit_pause_test_hook::arm(&root);
    let (refused, native) = tokio::join!(
        Box::pin(store.import_connector_reply(
            BOARD,
            &connector,
            &root,
            ConnectorPostInput {
                after: Some(&receipt.message_id),
                ..input(&channel, None, RELEASE_THREAD, external)
            },
        )),
        async {
            pause.reached.notified().await;
            let native = Box::pin(store.write_message(
                BOARD,
                &manager,
                &root,
                None,
                native_reply("msg-01jd0000000000000000000004"),
            ))
            .await;
            pause.resume.notify_one();
            native
        }
    );
    native?;
    assert!(refused.is_err(), "the retry finds a newer last message");
    assert_eq!(
        message_id_holder(&store, &reply_id).await?,
        None,
        "the refused import gave back the message id it reserved before the conflict"
    );
    Ok(())
}

#[tokio::test]
async fn another_pending_import_keeps_its_shared_message_id() -> Result<()> {
    let (_server, store, manager, connector, channel) = started_with_manager().await?;
    let external = "external/message-id-shared";
    let receipt = Box::pin(store.import_connector_root(
        BOARD,
        &connector,
        input(&channel, Some("root"), SHARED_THREAD, "external/root"),
    ))
    .await?;
    let root = receipt.thread_id;
    let reply_id = imported_reply_id(BOARD, &connector, &root, SHARED_THREAD, external)?;

    // The anchored import reserves the reply's message id and waits before its append.
    let first = commit_pause_test_hook::arm(&root);
    let mut anchored = Box::pin(store.import_connector_reply(
        BOARD,
        &connector,
        &root,
        ConnectorPostInput {
            after: Some(&receipt.message_id),
            ..input(&channel, None, SHARED_THREAD, external)
        },
    ));
    tokio::select! {
        () = first.reached.notified() => {}
        result = &mut anchored => panic!("the anchored import finished early: {:?}", result.map(|_| ())),
    }
    Box::pin(store.write_message(
        BOARD,
        &manager,
        &root,
        None,
        native_reply("msg-01jd0000000000000000000005"),
    ))
    .await?;

    // An unanchored import of the same message relies on the same id and waits before its append.
    let second = commit_pause_test_hook::arm(&root);
    let mut unanchored = Box::pin(store.import_connector_reply(
        BOARD,
        &connector,
        &root,
        input(&channel, None, SHARED_THREAD, external),
    ));
    tokio::select! {
        () = second.reached.notified() => {}
        result = &mut unanchored => panic!("the unanchored import finished early: {:?}", result.map(|_| ())),
    }

    first.resume.notify_one();
    assert!(
        anchored.await.is_err(),
        "the anchored import finds a newer last message"
    );
    assert_eq!(
        message_id_holder(&store, &reply_id).await?.as_deref(),
        Some(root.as_str()),
        "the refused import leaves the id the pending import relies on"
    );

    second.resume.notify_one();
    assert_eq!(unanchored.await?.message_id, reply_id);
    assert_eq!(copies_of(&store, &root, external).await?, 1);
    Ok(())
}
