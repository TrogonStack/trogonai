#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::board::BoardCommand;
use board_domain::thread::{ThreadCommand, ThreadState};
use std::collections::BTreeSet;
use std::time::Duration;

use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use board_domain::thread::{Content, ThreadAction};
use board_runtime::{Store, access::Caller};
use trogon_decider_runtime::Snapshot;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot, encode_snapshot};
use trogonai_board_proto::{state_v1::BoardStateSnapshot, v1::ChannelPath};

async fn snapshot_bytes(bucket: &async_nats::jetstream::kv::Store, key: &str) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(data) = bucket.get(key).await.unwrap() {
                return data.to_vec();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("command persisted a board-scoped snapshot")
}

#[tokio::test]
async fn tenant_permission_bootstraps_the_principal_and_role_changes_cap_existing_grants() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd_01jd0000000000000000000000";
    let thread = "thr_01jd0000000000000000000001";
    let mut caller = Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("user-ada".to_string().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ]),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: false,
        profile: Some("builder".into()),
    };
    let create = BoardAction::Create {
        name: "Operations".into(),
    };
    assert!(store.mutate_board(board, &caller, create.clone()).await.is_err());
    assert!(store.board_state(board).await.unwrap().name().is_none());
    caller.can_create_board = true;
    let result = store.mutate_board(board, &caller, create.clone()).await.unwrap();
    assert_eq!(result.events.as_slice().len(), 2);
    assert_eq!(result.state.grants().count(), 1);
    let granted = serde_json::to_vec(&(result.stream_position.as_u64(), &result.state)).unwrap();
    let ahead = serde_json::to_vec(&(1_000, &result.state)).unwrap();
    assert!(store.mutate_board(board, &caller, create).await.is_err());
    let post = ThreadAction::Post {
        channel: "ops/eu".into(),
        content: Content {
            markdown: "ship".into(),
            ..Default::default()
        },
        labels: Default::default(),
    };
    let first = store
        .write_message(board, &caller, thread, Some("once".into()), post.clone())
        .await
        .unwrap();
    let second = store
        .write_message(board, &caller, thread, Some("once".into()), post)
        .await
        .unwrap();
    assert_eq!(first.cursor, second.cursor);
    let path = "ops/eu".parse().unwrap();
    let events = server.jetstream().await.get_stream("BOARD_EVENTS").await.unwrap();
    let initial_readers = events.get_info().await.unwrap().state.consumer_count;
    for _ in 0..8 {
        store.board_state(board).await.unwrap();
    }
    let remaining_readers = events.get_info().await.unwrap().state.consumer_count;
    assert!(
        remaining_readers <= initial_readers,
        "completed reads left consumers: {initial_readers} -> {remaining_readers}"
    );
    let state = store.board_state(board).await.unwrap();
    assert!(state.channels().contains(&path));
    assert_eq!(
        store
            .read_thread(board, &caller, thread)
            .await
            .unwrap()
            .root()
            .unwrap()
            .author,
        "user-ada+builder"
    );
    caller.access.role_cap = BTreeSet::from([Permission::Read]);
    assert_eq!(
        store
            .channel_access(board, &caller.access, &path)
            .await
            .unwrap()
            .permissions,
        caller.access.role_cap
    );
    assert_eq!(state.resolve(&caller.access, &path).permissions, caller.access.role_cap);
    assert!(
        store
            .mutate_board(
                board,
                &caller,
                BoardAction::Revoke {
                    grant_id: "creator".into()
                }
            )
            .await
            .is_err()
    );
    caller.access.role_cap.insert(Permission::Manage);
    store
        .mutate_board(
            board,
            &caller,
            BoardAction::Revoke {
                grant_id: "creator".into(),
            },
        )
        .await
        .unwrap();
    let snapshots = server.jetstream().await.get_key_value("board-snapshots").await.unwrap();
    caller.access.role_cap.insert(Permission::Post);
    assert!(
        result
            .state
            .resolve(&caller.access, &path)
            .permissions
            .contains(&Permission::Post)
    );
    for cached in [granted, ahead, b"broken".to_vec()] {
        snapshots
            .put(format!("read.v1.{board}.{board}"), cached.into())
            .await
            .unwrap();
        let error = store
            .mutate_board(
                board,
                &caller,
                BoardAction::CreateChannel {
                    path: "denied".parse().unwrap(),
                },
            )
            .await
            .unwrap_err();
        assert!(
            error
                .chain()
                .any(|cause| matches!(cause.downcast_ref(), Some(board_runtime::access::AccessError::Denied))),
            "the recovered board state must deny the former grant: {error:#}"
        );
    }
    caller.access.role_cap.remove(&Permission::Manage);
    caller.access.role_cap.remove(&Permission::Post);
    assert!(
        store
            .channel_access(board, &caller.access, &path)
            .await
            .unwrap()
            .permissions
            .is_empty()
    );
}

#[tokio::test]
async fn mutations_snapshot_sparse_positions_and_restore_threads_with_the_same_id() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let boards = ["brd_01jd0000000000000000000000", "brd_01jd0000000000000000000001"];
    let thread = "thr_01jd0000000000000000000001";
    let command = |action| ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: thread.into(),
        actor: "ada".into(),
        idempotency_key: None,
        action,
    };
    let edit = |revision| {
        command(ThreadAction::Edit {
            id: thread.into(),
            if_revision: Some(revision),
            content: Content::default(),
        })
    };
    let mut first = [0; 2];
    let mut last = [0; 2];
    for (index, board) in boards.iter().enumerate() {
        first[index] = store
            .thread(
                board,
                &command(ThreadAction::Post {
                    channel: format!("team-{index}"),
                    content: Content::default(),
                    labels: Default::default(),
                }),
            )
            .await
            .unwrap()
            .stream_position
            .as_u64();
    }
    for revision in 1..64 {
        for (index, board) in boards.iter().enumerate() {
            last[index] = store
                .thread(board, &edit(revision))
                .await
                .unwrap()
                .stream_position
                .as_u64();
        }
    }
    let bucket = js.get_key_value("board-snapshots").await.unwrap();
    let events = js.get_stream("BOARD_EVENTS").await.unwrap();
    for (index, board) in boards.iter().enumerate() {
        let key = format!("read.v1.{board}.{thread}");
        let data = snapshot_bytes(&bucket, &key).await;
        let encoded = trogon_decider_runtime::snapshot::EncodedSnapshot::from_bytes(&data).unwrap();
        assert_eq!(encoded.r#type, "trogonai.board.threads.state.v1.ThreadStateSnapshot");
        let snapshot = trogon_decider_runtime::snapshot::decode_snapshot::<
            board_domain::thread::state_v1::ThreadStateSnapshot,
        >(encoded)
        .unwrap();
        let position = snapshot.position.as_u64();
        let state = ThreadState::try_from(snapshot.payload).unwrap();
        assert_eq!(position, last[index]);
        assert!(position - first[index] > 63);
        assert_eq!(state.channel, Some(format!("team-{index}")));
        // Removing the creation event from this disposable fixture forces the next command to resume.
        events.delete_message(first[index]).await.unwrap();
        let next = store.thread(board, &edit(64)).await.unwrap().state;
        assert_eq!(next.channel, state.channel);
        assert_eq!(next.root().unwrap().revision, 65);
        assert_eq!(store.thread_state(board, thread).await.unwrap(), next);
    }
}

#[tokio::test]
async fn read_snapshots_resume_at_the_last_applied_event_across_multiple_pages() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let board = "brd_01jd0000000000000000000000";
    let created = store
        .board(
            &BoardCommand::new(
                board,
                &BoardAction::Create {
                    name: "Large board".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    for i in 0..64 {
        store
            .board(
                &BoardCommand::new(
                    board,
                    &BoardAction::CreateChannel {
                        path: format!("channel-{i}").parse().unwrap(),
                    },
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }
    let bucket = js.get_key_value("board-snapshots").await.unwrap();
    let key = format!("read.v1.{board}.{board}");
    let snapshot = decode_snapshot::<trogonai_board_proto::state_v1::BoardStateSnapshot>(
        EncodedSnapshot::from_bytes(&snapshot_bytes(&bucket, &key).await).unwrap(),
    )
    .unwrap();
    let position = snapshot.position.as_u64();
    let state = board_domain::board::Board::try_from(snapshot.payload).unwrap();
    assert_eq!(position, state.channels().len() as u64 + 1);
    assert!(position >= 64);
    bucket.delete(&key).await.unwrap();
    assert_eq!(store.board_state(board).await.unwrap().channels().len(), 64);
    let snapshot = decode_snapshot::<trogonai_board_proto::state_v1::BoardStateSnapshot>(
        EncodedSnapshot::from_bytes(&snapshot_bytes(&bucket, &key).await).unwrap(),
    )
    .unwrap();
    let position = snapshot.position.as_u64();
    let state = board_domain::board::Board::try_from(snapshot.payload).unwrap();
    assert_eq!((position, state.channels().len()), (65, 64));
    js.get_stream("BOARD_EVENTS")
        .await
        .unwrap()
        .delete_message(created.stream_position.as_u64())
        .await
        .unwrap();
    store
        .board(
            &BoardCommand::new(
                board,
                &BoardAction::CreateChannel {
                    path: "next".parse().unwrap(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let resumed = Store::open(js).await.unwrap().board_state(board).await.unwrap();
    assert_eq!(resumed.name(), Some("Large board"));
    assert_eq!(resumed.channels().len(), 65);
    assert!(resumed.channels().contains(&"next".parse().unwrap()));
}

#[tokio::test]
async fn invalid_board_snapshot_replays_history_for_reads_and_commands() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let board = "brd_01jd0000000000000000000000";
    let created = store
        .board(
            &BoardCommand::new(
                board,
                &BoardAction::Create {
                    name: "Operations".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let channel = ChannelPath {
        value: "phantom".into(),
    };
    let corrupt = BoardStateSnapshot {
        name: Some("Untrusted".into()),
        channels: vec![channel.clone(), channel],
        ..Default::default()
    };
    let snapshot = encode_snapshot(&Snapshot::new(created.stream_position, corrupt)).unwrap();
    js.get_key_value("board-snapshots")
        .await
        .unwrap()
        .put(
            format!("read.v1.{board}.{board}"),
            snapshot.into_bytes().unwrap().into(),
        )
        .await
        .unwrap();

    assert_eq!(store.board_state(board).await.unwrap(), created.state);
    let added = store
        .board(
            &BoardCommand::new(
                board,
                &BoardAction::CreateChannel {
                    path: "ops".parse().unwrap(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(added.state.name(), Some("Operations"));
    assert_eq!(added.state.channels(), &BTreeSet::from(["ops".parse().unwrap()]));
    assert_eq!(store.board_state(board).await.unwrap(), added.state);
}
