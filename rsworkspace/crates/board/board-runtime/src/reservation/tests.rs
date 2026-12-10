use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use board_domain::reservation::{ClaimAction, ReservationError};
use board_domain::{
    board::{BoardAction, BoardCommand},
    thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadError},
};

use super::{Claimed, Reserved, claim_pause_test_hook, constants, message_identity, reservation_id};
use crate::{Store, test_support::Server};
use futures_util::StreamExt;
use tokio::sync::Barrier;

const BOARD: &str = "brd-01jd0000000000000000000000";
const LEFT: &str = "thr-01jd0000000000000000000001";
const RIGHT: &str = "thr-01jd0000000000000000000002";
const MESSAGE: &str = "msg-01jd0000000000000000000001";

fn command(thread: &str, action: ThreadAction) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: thread.into(),
        actor: "ada".into(),
        idempotency_key: None,
        action,
    }
}

fn post(thread: &str) -> ThreadCommand {
    command(
        thread,
        ThreadAction::Post {
            channel: "dev".into(),
            content: Content::default(),
            labels: Labels::new(),
        },
    )
}

fn reply(thread: &str, id: &str) -> ThreadCommand {
    command(
        thread,
        ThreadAction::Reply {
            no_sync: None,
            reply_to: None,
            id: id.into(),
            after: None,
            content: Content::default(),
            labels: Labels::new(),
        },
    )
}

async fn started() -> (Server, Store) {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create {
                name: "Reservations".into(),
            },
        })
        .await
        .unwrap();
    for thread in [LEFT, RIGHT] {
        store.thread(BOARD, &post(thread)).await.unwrap();
    }
    (server, store)
}

async fn none() -> Result<Option<String>> {
    Ok(None)
}

async fn reservation_events(store: &Store, identity: &str) -> u64 {
    let subject = format!(
        "trogonai.board.v1.events.{BOARD}.reservation.{}",
        reservation_id(identity)
    );
    match store.stream().get_last_raw_message_by_subject(&subject).await {
        Ok(message) => message.sequence,
        Err(_) => 0,
    }
}

#[tokio::test]
async fn the_same_owner_reserving_again_appends_nothing() {
    let (_server, store) = started().await;

    assert_eq!(
        store.reserve(BOARD, "key", LEFT, none).await.unwrap(),
        Reserved::Acquired
    );
    let landed = reservation_events(&store, "key").await;
    assert_ne!(landed, 0);

    assert_eq!(store.reserve(BOARD, "key", LEFT, none).await.unwrap(), Reserved::Held);
    assert_eq!(reservation_events(&store, "key").await, landed);
}

#[tokio::test]
async fn a_different_owner_is_refused_and_told_the_holder() {
    let (_server, store) = started().await;

    assert_eq!(
        store.reserve(BOARD, "key", LEFT, none).await.unwrap(),
        Reserved::Acquired
    );
    assert_eq!(
        store.reserve(BOARD, "key", RIGHT, none).await.unwrap(),
        Reserved::Taken { owner: LEFT.into() }
    );
}

#[tokio::test]
async fn only_the_holder_releases_and_the_key_is_then_free() {
    let (_server, store) = started().await;

    assert_eq!(
        store.reserve(BOARD, "key", LEFT, none).await.unwrap(),
        Reserved::Acquired
    );
    store.release(BOARD, "key", RIGHT, None).await.unwrap();
    assert_eq!(
        store.reservation_holder(BOARD, "key", none).await.unwrap().as_deref(),
        Some(LEFT)
    );

    store.release(BOARD, "key", LEFT, None).await.unwrap();
    assert_eq!(store.reservation_holder(BOARD, "key", none).await.unwrap(), None);
    store.release(BOARD, "key", LEFT, None).await.unwrap();
    assert_eq!(
        store.reserve(BOARD, "key", RIGHT, none).await.unwrap(),
        Reserved::Acquired
    );
}

#[tokio::test]
async fn concurrent_claims_by_different_owners_have_one_winner() {
    let (_server, store) = started().await;

    let (left, right) = tokio::join!(
        store.reserve(BOARD, "key", LEFT, none),
        store.reserve(BOARD, "key", RIGHT, none)
    );
    let outcomes = [left.unwrap(), right.unwrap()];

    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == Reserved::Acquired)
            .count(),
        1
    );
}

#[tokio::test]
async fn a_reservation_miss_adopts_the_owner_recorded_before_reservations_existed() {
    let (_server, store) = started().await;
    let consulted = AtomicUsize::new(0);
    let legacy = || async {
        consulted.fetch_add(1, Ordering::SeqCst);
        Ok(Some(LEFT.to_owned()))
    };

    assert_eq!(
        store.reserve(BOARD, "key", RIGHT, legacy).await.unwrap(),
        Reserved::Taken { owner: LEFT.into() }
    );
    assert_eq!(consulted.load(Ordering::SeqCst), 1);

    // The reservation is now the authority: the index is not consulted again and the recorded owner holds it.
    assert_eq!(
        store
            .reserve(BOARD, "key", LEFT, || async {
                panic!("the index must not be read again")
            })
            .await
            .unwrap(),
        Reserved::Held
    );
    assert_eq!(
        store.reservation_holder(BOARD, "key", none).await.unwrap().as_deref(),
        Some(LEFT)
    );
}

#[tokio::test]
async fn a_message_posted_before_reservations_existed_still_belongs_to_its_thread() {
    let (_server, store) = started().await;
    // The append goes straight to the Thread subject, as history written by an older release did.
    store.append_thread(BOARD, &reply(LEFT, MESSAGE), None).await.unwrap();

    let error = store.reserve_message_id(BOARD, RIGHT, MESSAGE, None).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<ThreadError>(),
        Some(ThreadError::MessageExists)
    ));
    store.reserve_message_id(BOARD, LEFT, MESSAGE, None).await.unwrap();
}

#[tokio::test]
async fn a_reply_interrupted_after_reserving_its_id_completes_on_retry_and_excludes_other_threads() {
    let (_server, store) = started().await;
    // The crash: the id was reserved for LEFT, the Thread append never happened.
    store.reserve_message_id(BOARD, LEFT, MESSAGE, None).await.unwrap();
    assert!(
        store
            .thread_state(BOARD, LEFT)
            .await
            .unwrap()
            .message(MESSAGE)
            .is_none()
    );

    let error = store.thread(BOARD, &reply(RIGHT, MESSAGE)).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<ThreadError>(),
        Some(ThreadError::MessageExists)
    ));

    store.thread(BOARD, &reply(LEFT, MESSAGE)).await.unwrap();
    assert!(
        store
            .thread_state(BOARD, LEFT)
            .await
            .unwrap()
            .message(MESSAGE)
            .is_some()
    );
    assert!(
        store
            .thread_state(BOARD, RIGHT)
            .await
            .unwrap()
            .message(MESSAGE)
            .is_none()
    );
}

#[tokio::test]
async fn legacy_reply_claim_orders_two_pinned_fingerprints_on_the_thread() -> Result<()> {
    let (_server, store) = started().await;
    let identity = message_identity(MESSAGE)?;
    store.reserve(BOARD, &identity, LEFT, none).await?;
    let state = store.thread_state(BOARD, LEFT).await?;
    let mut commands = Vec::new();
    for key in ["first", "second"] {
        let mut cmd = reply(LEFT, MESSAGE);
        cmd.idempotency_key = Some(key.into());
        if let ThreadAction::Reply { content, .. } = &mut cmd.action {
            content.markdown = key.into();
        }
        commands.push(store.bind_request(BOARD, cmd, &state).await?);
    }
    assert_ne!(commands[0].fingerprint()?, commands[1].fingerprint()?);
    let barrier = Barrier::new(2);
    let write = |index: usize| {
        let cmd = &commands[index];
        let barrier = &barrier;
        let store = &store;
        async move {
            barrier.wait().await;
            store.thread(BOARD, cmd).await
        }
    };
    let (left, right) = tokio::join!(write(0), write(1));
    let (winner, landed, error) = match (left, right) {
        (Ok(landed), Err(error)) => (0, landed, error),
        (Err(error), Ok(landed)) => (1, landed, error),
        _ => anyhow::bail!("expected exactly one successful reply"),
    };
    assert!(
        error
            .chain()
            .any(|cause| cause.downcast_ref::<ThreadError>() == Some(&ThreadError::MessageExists))
    );
    let cmd = &commands[winner];
    let again = store.thread(BOARD, cmd).await.unwrap_err();
    assert!(again.chain().any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::AlreadyApplied { message_id, .. }) if message_id == MESSAGE)));
    let replay = store
        .original_receipt(BOARD, LEFT, &cmd.actor, cmd.idempotency_key.as_deref().unwrap())
        .await?;
    assert_eq!(replay.message_id, MESSAGE);
    assert_eq!(
        replay.cursor,
        crate::cursor::Cursor::at(BOARD, landed.stream_position.as_u64())
    );
    assert_eq!(
        store
            .thread_state(BOARD, LEFT)
            .await?
            .messages
            .iter()
            .filter(|entry| entry.id == MESSAGE)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn bound_root_retry_cannot_take_a_foreign_reservation_or_allocate_another_id() -> Result<()> {
    let (_server, store) = started().await;
    let mut cmd = post("");
    cmd.idempotency_key = Some("pinned-post".into());
    let initial = board_domain::thread::ThreadState::default();
    let original = store.bind_request(BOARD, cmd.clone(), &initial).await?;
    let id = original.thread_id.clone();
    let barrier = Barrier::new(2);
    let (foreign, retry) = tokio::join!(
        async {
            let key = super::thread_identity(&id)?;
            let result = store
                .transfer_claim(
                    BOARD,
                    &key,
                    "foreign/root",
                    "foreign-transfer",
                    board_domain::reservation::ClaimAction::Acquire,
                    None,
                )
                .await;
            barrier.wait().await;
            result
        },
        async {
            let resolved = store.bind_request(BOARD, cmd, &initial).await?;
            assert_eq!(resolved.thread_id, id);
            barrier.wait().await;
            store.thread(BOARD, &resolved).await
        },
    );
    assert_eq!(foreign?, Reserved::Held);
    assert!(
        retry
            .unwrap_err()
            .chain()
            .any(|cause| cause.downcast_ref::<ThreadError>() == Some(&ThreadError::ThreadExists))
    );
    assert!(store.thread_state(BOARD, &id).await?.root().is_none());
    let mut subjects = store
        .stream()
        .info_with_subjects(format!("trogonai.board.v1.events.{BOARD}.thread.*"))
        .await?;
    let mut materialized = Vec::new();
    while let Some(subject) = subjects.next().await {
        materialized.push(subject?.0);
    }
    assert_eq!(materialized.len(), 2);
    Ok(())
}

#[tokio::test]
async fn cancelling_a_transfer_excludes_its_late_claim_even_after_another_owner_acquires() -> Result<()> {
    let (_server, store) = started().await;
    let key = message_identity(MESSAGE)?;
    let barrier = Barrier::new(2);
    let (claim, cancel) = tokio::join!(
        async {
            barrier.wait().await;
            store
                .transfer_claim(BOARD, &key, LEFT, "moving", ClaimAction::Acquire, None)
                .await
        },
        async {
            barrier.wait().await;
            store
                .transfer_claim(BOARD, &key, LEFT, "moving", ClaimAction::Release, None)
                .await
        }
    );
    assert_eq!(cancel?, Reserved::Held);
    if let Err(error) = claim {
        assert!(error.chain().any(|cause| matches!(
            cause.downcast_ref::<ReservationError>(),
            Some(ReservationError::Cancelled)
        )));
    }
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, RIGHT, "other", ClaimAction::Acquire, None)
            .await?,
        Reserved::Held
    );
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, LEFT, "moving", ClaimAction::Release, None)
            .await?,
        Reserved::Held
    );
    let late = store
        .transfer_claim(BOARD, &key, LEFT, "moving", ClaimAction::Acquire, None)
        .await
        .unwrap_err();
    assert!(late.chain().any(|cause| matches!(
        cause.downcast_ref::<ReservationError>(),
        Some(ReservationError::Cancelled)
    )));
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, RIGHT, "other", ClaimAction::Acquire, None)
            .await?,
        Reserved::Held
    );
    Ok(())
}

#[tokio::test]
async fn a_claim_that_reserves_on_its_last_attempt_is_returned_for_release() -> Result<()> {
    let (_server, store) = started().await;
    let identity = "last-attempt";
    let other_write = Some([7; 32]);
    assert_eq!(
        store
            .reserve_fingerprinted(BOARD, identity, LEFT, other_write, none)
            .await?,
        Reserved::Acquired
    );
    let pause = claim_pause_test_hook::arm(identity);
    let mut claim = Box::pin(store.claim(BOARD, identity, LEFT, None, none));
    for attempt in 1..=constants::ATTEMPTS {
        // The other write gives the key back before the share, so the share finds nobody.
        tokio::select! {
            () = pause.reached.notified() => {}
            claimed = &mut claim => panic!("claim ended before attempt {attempt}: {claimed:?}"),
        }
        store.release(BOARD, identity, LEFT, other_write).await?;
        pause.resume.notify_one();
        // The other write takes the key again before every reservation but the last one.
        tokio::select! {
            () = pause.reached.notified() => {}
            claimed = &mut claim => panic!("claim ended before attempt {attempt}: {claimed:?}"),
        }
        if attempt < constants::ATTEMPTS {
            assert_eq!(
                store
                    .reserve_fingerprinted(BOARD, identity, LEFT, other_write, none)
                    .await?,
                Reserved::Acquired
            );
        }
        pause.resume.notify_one();
    }
    let Claimed::Exclusive(claimed) = claim.await? else {
        panic!("the last reservation acquired the key alone");
    };
    drop(pause);
    assert_eq!(
        store.reservation_holder(BOARD, identity, none).await?.as_deref(),
        Some(LEFT)
    );
    store.release_exclusive(BOARD, &claimed).await?;
    assert_eq!(store.reservation_holder(BOARD, identity, none).await?, None);
    Ok(())
}
