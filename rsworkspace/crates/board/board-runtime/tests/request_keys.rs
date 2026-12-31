#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    thread::{Content, ThreadAction, ThreadError},
};
use board_runtime::{Store, access::Caller};
use buffa::Message as _;
use std::collections::BTreeSet;
use trogonai_board_coordination_proto::requests;

const BOARD: &str = "brd_01jd0000000000000000000000";
const OTHER: &str = "brd_01jd0000000000000000000001";
const A: &str = "thr_01jd0000000000000000000001";
const B: &str = "thr_01jd0000000000000000000002";

fn post(text: &str) -> ThreadAction {
    ThreadAction::Post {
        channel: "dev".into(),
        content: Content {
            markdown: text.into(),
            ..Default::default()
        },
        labels: Default::default(),
    }
}

fn key(s: &str) -> Option<String> {
    Some(s.into())
}

#[tokio::test]
async fn binds_requests_across_threads_and_recovers_server_assigned_ids() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let owner = Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        can_create_board: true,
        profile_details: None,
        credential_until: None,
        profile: None,
    };
    for board in [BOARD, OTHER] {
        store
            .mutate_board(board, &owner, BoardAction::Create { name: "Review".into() })
            .await
            .unwrap();
    }
    let (first, second) = tokio::join!(
        store.write_message(BOARD, &owner, A, key("race"), post("hello")),
        store.write_message(BOARD, &owner, B, key("race"), post("hello")),
    );
    let (winner, loser) = match (first, second) {
        (Ok(a), Err(e)) | (Err(e), Ok(a)) => (a, e),
        _ => panic!("one destination must win"),
    };
    assert_eq!(loser.downcast_ref::<ThreadError>(), Some(&ThreadError::KeyConflict));
    let empty = if winner.thread_id == A { B } else { A };
    assert!(store.thread_state(BOARD, empty).await.unwrap().root().is_none());
    let mut peer = owner.clone();
    peer.profile = Some("build".into());
    store
        .write_message(BOARD, &peer, empty, key("race"), post("another actor"))
        .await
        .unwrap();
    store
        .write_message(OTHER, &owner, empty, key("race"), post("another board"))
        .await
        .unwrap();

    let (one, two) = tokio::join!(
        store.write_message(BOARD, &owner, "", key("auto"), post("hello")),
        store.write_message(BOARD, &owner, "", key("auto"), post("hello")),
    );
    let one = one.unwrap();
    let two = two.unwrap();
    assert!(one.thread_id.starts_with("thr_"));
    assert_eq!((&one.thread_id, &one.cursor), (&two.thread_id, &two.cursor));
    let conflict = store
        .write_message(BOARD, &owner, "", key("auto"), post("different"))
        .await
        .unwrap_err();
    assert_eq!(conflict.downcast_ref::<ThreadError>(), Some(&ThreadError::KeyConflict));
    let reply = ThreadAction::Reply {
        no_sync: None,
        reply_to: None,
        id: String::new(),
        after: Some(one.thread_id.clone()),
        content: Content::default(),
        labels: Default::default(),
    };
    let (r1, r2) = tokio::join!(
        store.write_message(BOARD, &owner, &one.thread_id, key("reply"), reply.clone()),
        store.write_message(BOARD, &owner, &one.thread_id, key("reply"), reply.clone()),
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert!(r1.message_id.starts_with("msg_"));
    for malformed in [
        one.thread_id.replacen("thr_", "thr-", 1),
        r1.message_id.replacen("msg_", "msg-", 1),
    ] {
        let error = store
            .resolve_thread_id(BOARD, &owner.access, &malformed)
            .await
            .unwrap_err();
        assert!(error.is::<board_runtime::InvalidRequest>());
    }
    assert_eq!(
        store
            .resolve_thread_id(BOARD, &owner.access, &r1.message_id)
            .await
            .unwrap(),
        one.thread_id
    );
    assert_eq!((&r1.message_id, &r1.cursor), (&r2.message_id, &r2.cursor));
    let task = ThreadAction::CreateTask {
        channel: "dev".into(),
        content: Content::default(),
        labels: Default::default(),
        needs: Default::default(),
        assignee: None,
    };
    let first = store
        .write_message(BOARD, &owner, "", key("task"), task.clone())
        .await
        .unwrap();
    assert!(first.thread_id.starts_with("thr_"));
    // Admit only the request binding, reject the thread append after it, then reconnect a fresh writer.
    let info = js
        .get_stream("BOARD_EVENTS")
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .clone();
    let mut full = info.config.clone();
    full.max_messages = (info.state.messages + 1).try_into().unwrap();
    full.discard = async_nats::jetstream::stream::DiscardPolicy::New;
    js.update_stream(&full).await.unwrap();
    assert!(
        store
            .write_message(BOARD, &owner, "", key("interrupted"), post("survive"))
            .await
            .is_err()
    );
    let slot = URL_SAFE_NO_PAD.encode(Sha256::digest(
        serde_json::to_vec(&(BOARD, owner.actor(), "interrupted")).unwrap(),
    ));
    let bound = js
        .get_stream("BOARD_EVENTS")
        .await
        .unwrap()
        .get_last_raw_message_by_subject(&format!("trogonai.board.v1.events.tenant.requests.{slot}"))
        .await
        .unwrap();
    // Each event payload is the oneof case message; its type travels in the headers.
    let binding = requests::v1::RequestBound::decode_from_slice(&bound.payload).unwrap();
    let reserved = binding.thread.as_str();
    assert!(store.thread_state(BOARD, reserved).await.unwrap().root().is_none());
    js.update_stream(&info.config).await.unwrap();
    drop(store);
    let restarted = Store::open(js).await.unwrap();
    let resumed = restarted
        .write_message(BOARD, &owner, "", key("interrupted"), post("survive"))
        .await
        .unwrap();
    assert_eq!(resumed.thread_id, reserved);
    let replay = restarted
        .write_message(BOARD, &owner, "", key("task"), task)
        .await
        .unwrap();
    assert_eq!((first.thread_id, first.cursor), (replay.thread_id, replay.cursor));
    let latest = restarted.thread_state(BOARD, &one.thread_id).await.unwrap();
    assert_eq!(latest.message_order, [one.thread_id, r1.message_id]);
}
