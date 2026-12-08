#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use async_nats::jetstream::stream;
use board_domain::board::{AccessContext, Permission, Principal};
use board_runtime::{
    access::Caller,
    tasks::{PlanNeed, PlanTask},
};
use futures_util::TryStreamExt;

use board_domain::{
    board::{BoardAction, BoardCommand},
    task::TaskCommand,
    thread::{Content, Labels, ThreadAction, ThreadCommand},
};
use board_runtime::{
    Store,
    tasks::{ClaimNext, TaskQueue},
};
use std::collections::BTreeSet;

const BOARD: &str = "brd-01jd0000000000000000000000";
const WORK: &str = "thr-01jd0000000000000000000001";
const REVIEW: &str = "thr-01jd0000000000000000000002";

#[tokio::test]
async fn dependencies_wake_a_review_and_claim_redelivery_does_not_consume_it() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "Test".into() },
        })
        .await
        .unwrap();
    for (thread, needs) in [(WORK, BTreeSet::new()), (REVIEW, BTreeSet::from([WORK.into()]))] {
        store
            .thread(
                BOARD,
                &ThreadCommand {
                    actor_profile: None,
                    actor_is_workload: false,
                    can_write_locked: false,
                    actor: "planner".into(),
                    thread_id: thread.into(),
                    idempotency_key: None,
                    action: ThreadAction::CreateTask {
                        assignee: None,
                        channel: "dev".into(),
                        content: Content::default(),
                        labels: Labels::new(),
                        needs,
                    },
                },
            )
            .await
            .unwrap();
    }
    let queue = TaskQueue::open(&store).await.unwrap();
    let mut claim = ClaimNext {
        actor: "ada".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "work".into(),
    };
    assert_eq!(queue.claim_next(BOARD, &claim).await.unwrap().unwrap().0, WORK);
    store
        .thread(
            BOARD,
            &ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                actor: "ada".into(),
                thread_id: WORK.into(),
                idempotency_key: None,
                action: ThreadAction::Task {
                    command: TaskCommand::Complete { epoch: 1 },
                    now_ms: crate_time(),
                },
            },
        )
        .await
        .unwrap();
    queue.tick(BOARD).await.unwrap();
    assert_eq!(queue.claim_next(BOARD, &claim).await.unwrap().unwrap().0, WORK);
    let original = queue.claim_next(BOARD, &claim).await.unwrap().unwrap().1;
    assert_eq!(original.task().unwrap().status().as_str(), "claimed");
    claim.idempotency_key = "review".into();
    assert_eq!(queue.claim_next(BOARD, &claim).await.unwrap().unwrap().0, REVIEW);
}

fn crate_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[tokio::test]
async fn large_labels_and_long_channel_names_span_ready_pages_without_an_oversized_kv_value() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    js.create_stream(stream::Config {
        name: "BOARD_EVENTS".into(),
        subjects: vec!["trogonai.board.v1.events.>".into()],
        allow_atomic_publish: true,
        first_sequence: Some(249),
        ..Default::default()
    })
    .await
    .unwrap();
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "Pages".into() },
        })
        .await
        .unwrap();
    let channel = "engineering".repeat(500);
    let large = "v".repeat(100_000);
    let mut ids = Vec::new();
    for i in 0..12 {
        let id = format!("thr-01jd{:022}", i);
        let mut cmd = create(&id);
        if let ThreadAction::CreateTask {
            channel: path, labels, ..
        } = &mut cmd.action
        {
            path.clone_from(&channel);
            labels.insert("context".into(), large.clone());
            labels.insert("queue".into(), if i >= 8 { "later" } else { "earlier" }.into());
        }
        store.thread(BOARD, &cmd).await.unwrap();
        ids.push(id);
    }
    let queue = TaskQueue::open(&store).await.unwrap();
    let mut req = ClaimNext {
        actor: "worker".into(),
        channel,
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "first".into(),
    };
    assert_eq!(queue.claim_next(BOARD, &req).await.unwrap().unwrap().0, ids[0]);
    req.idempotency_key = "page-two".into();
    req.labels.insert("queue".into(), "later".into());
    assert_eq!(queue.claim_next(BOARD, &req).await.unwrap().unwrap().0, ids[8]);
    let ready = js.get_key_value("board-ready-tasks").await.unwrap();
    let mut keys = ready.keys().await.unwrap();
    let mut page_count = 0;
    while let Some(key) = keys.try_next().await.unwrap() {
        assert!(key.len() < 200, "keys remain independent of the channel length");
        if key.starts_with("v2.ready.") {
            page_count += 1;
            assert!(
                ready.get(key).await.unwrap().unwrap().len() < 16 * 1024,
                "index pages contain only bounded references"
            );
        }
    }
    assert!(page_count > 8, "sequence numbers crossed a radix page boundary");
}

#[tokio::test]
async fn forward_plan_references_resume_in_original_input_order_and_preflight_invalid_rows() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let caller = Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person("planner".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Manage,
                Permission::Label,
            ]
            .into(),
            delegated_cap: None,
        },
    };
    store
        .mutate_board(BOARD, &caller, BoardAction::Create { name: "Plans".into() })
        .await
        .unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    let review = PlanTask {
        key: Some("review".into()),
        text: "review work".into(),
        labels: Labels::new(),
        needs: vec![PlanNeed::Key("work".into())],
        assignee: Some("reviewer".into()),
    };
    let work = PlanTask {
        key: Some("work".into()),
        text: "write".into(),
        labels: Labels::new(),
        needs: vec![],
        assignee: None,
    };
    let rows = vec![review.clone(), work.clone()];
    let ids = queue
        .create_plan(BOARD, &caller, "dev", "p1", rows.clone())
        .await
        .unwrap();
    let review_state = store.thread_state(BOARD, &ids[0]).await.unwrap();
    let duplicate = ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: ids[0].clone(),
        actor: caller.actor(),
        idempotency_key: Some(format!("board.plan.{}", ids[0])),
        action: ThreadAction::CreateTask {
            channel: "dev".into(),
            content: Content {
                markdown: review.text.clone(),
                ..Default::default()
            },
            labels: review.labels.clone(),
            needs: [ids[1].clone()].into(),
            assignee: review.assignee.clone(),
        },
    };
    assert!(matches!(
        review_state.decide(&duplicate),
        Err(board_domain::thread::ThreadError::AlreadyApplied { .. })
    ));
    assert!(
        store
            .write_message(BOARD, &caller, &ids[0], duplicate.idempotency_key, duplicate.action)
            .await
            .unwrap_err()
            .to_string()
            .contains("reserved idempotency key")
    );
    let review_state = review_state.task().unwrap();
    assert_eq!(review_state.assignee(), Some("reviewer"));
    assert!(review_state.needs().contains(&ids[1]));
    assert_eq!(
        store
            .thread_state(BOARD, &ids[1])
            .await
            .unwrap()
            .task()
            .unwrap()
            .status()
            .as_str(),
        "ready"
    );
    let before = js
        .get_stream("BOARD_EVENTS")
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .state
        .messages;
    assert_eq!(queue.create_plan(BOARD, &caller, "dev", "p1", rows).await.unwrap(), ids);
    let mut invalid = review;
    invalid.labels.insert("board.reserved".into(), "no".into());
    assert!(
        queue
            .create_plan(BOARD, &caller, "dev", "p2", vec![work, invalid])
            .await
            .is_err()
    );
    assert_eq!(
        js.get_stream("BOARD_EVENTS")
            .await
            .unwrap()
            .info()
            .await
            .unwrap()
            .state
            .messages,
        before
    );
}

fn create(id: &str) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        actor: "planner".into(),
        thread_id: id.into(),
        idempotency_key: Some(id.into()),
        action: ThreadAction::CreateTask {
            assignee: None,
            channel: "dev".into(),
            content: Content::default(),
            labels: Labels::new(),
            needs: Default::default(),
        },
    }
}

fn set_needs(id: &str, need: &str) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        actor: "planner".into(),
        thread_id: id.into(),
        idempotency_key: Some(format!("{id}.{need}")),
        action: ThreadAction::Task {
            now_ms: 0,
            command: TaskCommand::SetNeeds {
                needs: BTreeSet::from([need.into()]),
                completed: Default::default(),
            },
        },
    }
}

#[tokio::test]
async fn concurrent_dependency_commands_cannot_create_a_cycle() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "Graph".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    store.thread(BOARD, &create(REVIEW)).await.unwrap();
    let a = set_needs(WORK, REVIEW);
    let b = set_needs(REVIEW, WORK);
    let barrier = tokio::sync::Barrier::new(2);
    let apply = async |cmd: &ThreadCommand| {
        barrier.wait().await;
        store.thread(BOARD, cmd).await
    };
    let (first, second) = tokio::join!(apply(&a), apply(&b));
    assert_ne!(first.is_ok(), second.is_ok());
    let work_state = store.thread_state(BOARD, WORK).await.unwrap();
    let review_state = store.thread_state(BOARD, REVIEW).await.unwrap();
    let work = work_state.task().unwrap();
    let review = review_state.task().unwrap();
    assert_ne!(
        work.needs().iter().any(|need| need == REVIEW),
        review.needs().iter().any(|need| need == WORK)
    );
}

#[tokio::test]
async fn next_graph_writer_recovers_an_interrupted_accepted_intent() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create {
                name: "Recovery".into(),
            },
        })
        .await
        .unwrap();
    let first = store.thread(BOARD, &create(WORK)).await.unwrap();
    store.thread(BOARD, &create(REVIEW)).await.unwrap();
    let graph = js.get_key_value("board-task-needs").await.unwrap();
    graph
        .put(
            format!("graph.{BOARD}"),
            serde_json::to_vec(&serde_json::json!({
                "command":set_needs(WORK,REVIEW),"expected":first.stream_position.as_u64()
            }))
            .unwrap()
            .into(),
        )
        .await
        .unwrap();
    assert!(store.thread(BOARD, &set_needs(REVIEW, WORK)).await.is_err());
    assert!(
        store
            .thread_state(BOARD, WORK)
            .await
            .unwrap()
            .task()
            .unwrap()
            .needs()
            .iter()
            .any(|need| need == REVIEW)
    );
    let queue = TaskQueue::open(&store).await.unwrap();
    assert!(
        queue
            .validate_needs(BOARD, REVIEW, &BTreeSet::from([WORK.into()]))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn expired_lease_becomes_claimable_without_a_message_from_the_old_worker() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "Leases".into() },
        })
        .await
        .unwrap();
    store
        .thread(
            BOARD,
            &ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                actor: "planner".into(),
                thread_id: WORK.into(),
                idempotency_key: None,
                action: ThreadAction::CreateTask {
                    assignee: None,
                    channel: "dev".into(),
                    content: Content::default(),
                    labels: Labels::new(),
                    needs: Default::default(),
                },
            },
        )
        .await
        .unwrap();
    store
        .thread(
            BOARD,
            &ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                actor: "old".into(),
                thread_id: WORK.into(),
                idempotency_key: None,
                action: ThreadAction::Task {
                    command: TaskCommand::Claim { lease_ms: 100 },
                    now_ms: 1,
                },
            },
        )
        .await
        .unwrap();
    let req = ClaimNext {
        actor: "new".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "new".into(),
    };
    let queue = TaskQueue::open(&store).await.unwrap();
    let (_, state) = queue.claim_next(BOARD, &req).await.unwrap().unwrap();
    assert_eq!(state.task().unwrap().attempts(), 2);
}

async fn race_claim_requests(same_key: bool) {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "claims".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    let first = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60000,
        wait_ms: 0,
        idempotency_key: "first".into(),
    };
    let second = ClaimNext {
        idempotency_key: if same_key { "first" } else { "second" }.into(),
        ..first.clone()
    };
    let gate = tokio::sync::Barrier::new(2);
    let worker = async |req: &ClaimNext| {
        let queue = TaskQueue::open(&store).await.unwrap();
        gate.wait().await;
        queue.claim_next(BOARD, req).await.unwrap().map(|(id, _)| id)
    };
    let (a, b) = tokio::join!(worker(&first), worker(&second));
    if same_key {
        assert_eq!(a.as_deref(), Some(WORK));
        assert_eq!(a, b);
    } else {
        assert_ne!(a.is_some(), b.is_some());
    }
    assert_eq!(
        store
            .thread_state(BOARD, WORK)
            .await
            .unwrap()
            .task()
            .unwrap()
            .attempts(),
        1
    );
}

#[tokio::test]
async fn same_claim_key_concurrently_recovers_one_winner() {
    race_claim_requests(true).await;
}

#[tokio::test]
async fn different_claim_keys_race_one_ready_task() {
    race_claim_requests(false).await;
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn retry_recovers_a_claim_interrupted_after_pin_or_after_grant() {
    for point in [
        board_runtime::tasks::TaskInterruption::AfterPin,
        board_runtime::tasks::TaskInterruption::AfterThreadAppend,
    ] {
        let server = common::Server::start().await;
        let store = Store::open(server.jetstream().await).await.unwrap();
        store
            .board(&BoardCommand {
                board_id: BOARD.into(),
                action: BoardAction::Create { name: "recover".into() },
            })
            .await
            .unwrap();
        store.thread(BOARD, &create(WORK)).await.unwrap();
        let req = ClaimNext {
            actor: "worker".into(),
            channel: "dev".into(),
            labels: Default::default(),
            lease_ms: 60000,
            wait_ms: 0,
            idempotency_key: "retry".into(),
        };
        let mut before = TaskQueue::open(&store).await.unwrap();
        before.interrupt_at(point);
        assert!(
            before
                .claim_next(BOARD, &req)
                .await
                .unwrap_err()
                .to_string()
                .contains("interrupted after claim")
        );
        let resumed = TaskQueue::open(&store).await.unwrap();
        let (id, state) = resumed.claim_next(BOARD, &req).await.unwrap().unwrap();
        assert_eq!(id, WORK);
        assert_eq!(state.task().unwrap().attempts(), 1);
        assert!(
            resumed
                .claim_next(BOARD, &ClaimNext { wait_ms: 1, ..req })
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn imports_legacy_claim_slots_and_requires_a_receipt_for_a_winner() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "legacy".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    let bucket = js.get_key_value("board-task-needs").await.unwrap();
    let req = ClaimNext {
        actor: "a".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60000,
        wait_ms: 0,
        idempotency_key: "k".into(),
    };
    let key = format!("claim.{BOARD}.YQ.aw");
    let candidate = serde_json::json!({"thread":WORK,"revision":store.thread_state(BOARD,WORK).await.unwrap().root().unwrap().revision});
    let slot = |won| serde_json::to_vec(&serde_json::json!({"request":req,"candidate":candidate,"won":won})).unwrap();
    bucket.put(&key, slot(true).into()).await.unwrap();
    assert!(
        queue
            .claim_next(BOARD, &req)
            .await
            .unwrap_err()
            .downcast_ref::<board_runtime::tasks::LegacyClaimCorrupt>()
            .is_some()
    );
    assert!(bucket.get(&key).await.unwrap().is_some());
    bucket.put(&key, slot(false).into()).await.unwrap();
    let (_, won) = queue.claim_next(BOARD, &req).await.unwrap().unwrap();
    assert_eq!(won.task().unwrap().attempts(), 1);
    assert!(bucket.get(&key).await.unwrap().is_none());
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn tick_finishes_graph_proposals_interrupted_before_or_after_the_thread_effect() {
    for point in [
        board_runtime::tasks::TaskInterruption::AfterProposal,
        board_runtime::tasks::TaskInterruption::AfterGraphThreadAppend,
    ] {
        let server = common::Server::start().await;
        let store = Store::open(server.jetstream().await).await.unwrap();
        store
            .board(&BoardCommand {
                board_id: BOARD.into(),
                action: BoardAction::Create { name: "recover".into() },
            })
            .await
            .unwrap();
        store.thread(BOARD, &create(WORK)).await.unwrap();
        store.thread(BOARD, &create(REVIEW)).await.unwrap();
        let mut before = TaskQueue::open(&store).await.unwrap();
        before.interrupt_at(point);
        let edit = set_needs(WORK, REVIEW);
        assert!(
            before
                .interruptible_graph_command(BOARD, &edit)
                .await
                .unwrap_err()
                .to_string()
                .contains("interrupted after graph")
        );
        let recovered = TaskQueue::open(&store).await.unwrap();
        recovered.tick(BOARD).await.unwrap();
        let state = store.thread_state(BOARD, WORK).await.unwrap();
        assert_eq!(state.task().unwrap().needs(), &[REVIEW]);
        let revision = state.root().unwrap().revision;
        let retry = store.thread(BOARD, &edit).await.unwrap_err();
        assert!(retry.chain().any(|cause| matches!(
            cause.downcast_ref::<board_domain::thread::ThreadError>(),
            Some(board_domain::thread::ThreadError::AlreadyApplied { .. })
        )));
        recovered.tick(BOARD).await.unwrap();
        assert_eq!(
            store.thread_state(BOARD, WORK).await.unwrap().root().unwrap().revision,
            revision
        );
    }
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn two_reactors_resume_a_plan_after_the_target_append() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "reactor".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    queue.tick(BOARD).await.unwrap();
    let mut dependent = create(REVIEW);
    if let ThreadAction::CreateTask { needs, .. } = &mut dependent.action {
        needs.insert(WORK.into());
    }
    store.thread(BOARD, &dependent).await.unwrap();
    for cmd in [
        TaskCommand::Claim { lease_ms: 60000 },
        TaskCommand::Complete { epoch: 1 },
    ] {
        store
            .thread(
                BOARD,
                &ThreadCommand {
                    actor: "worker".into(),
                    idempotency_key: None,
                    action: ThreadAction::Task {
                        command: cmd,
                        now_ms: crate_time(),
                    },
                    ..create(WORK)
                },
            )
            .await
            .unwrap();
    }
    let mut interrupted = TaskQueue::open(&store).await.unwrap();
    interrupted.interrupt_at(board_runtime::tasks::TaskInterruption::BeforeReactionSettle);
    assert!(
        interrupted
            .tick(BOARD)
            .await
            .unwrap_err()
            .to_string()
            .contains("interrupted before reaction settle")
    );
    let affected = store.thread_state(BOARD, REVIEW).await.unwrap();
    let task = affected.task().unwrap();
    assert!(task.status().is_ready());
    assert_eq!(task.completed_needs(), &[WORK]);
    let position = affected.root().unwrap().revision;
    let gate = tokio::sync::Barrier::new(2);
    let worker = async || {
        let q = TaskQueue::open(&store).await.unwrap();
        gate.wait().await;
        q.tick(BOARD).await.unwrap();
    };
    tokio::join!(worker(), worker());
    assert_eq!(
        store
            .thread_state(BOARD, REVIEW)
            .await
            .unwrap()
            .root()
            .unwrap()
            .revision,
        position
    );
    let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
    let subject = format!("trogonai.board.v1.events.{BOARD}.task_reactor.reactor");
    let mut seen = BTreeSet::new();
    let mut next = 1;
    loop {
        let raw = match stream
            .raw_message_builder()
            .sequence(next)
            .next_by_subject(subject.as_str())
            .send()
            .await
        {
            Ok(raw) => raw,
            Err(e) if e.kind() == stream::RawMessageErrorKind::NoMessageFound => break,
            Err(e) => panic!("{e}"),
        };
        if raw
            .headers
            .get("Trogon-Event-Type")
            .is_some_and(|v| v.as_str() == "trogonai.board.tasks.v1.ReactionPlanned")
        {
            let plan =
                <trogonai_proto::board::tasks::v1::ReactionPlanned as buffa::Message>::decode_from_slice(&raw.payload)
                    .unwrap();
            assert!(seen.insert(plan.source_sequence));
        }
        next = raw.sequence + 1;
    }
    let dependent = store.thread_state(BOARD, REVIEW).await.unwrap();
    assert!(
        dependent
            .receipts
            .iter()
            .all(|actor| actor.actor != "board.reactor" || actor.entries.is_empty())
    );
    assert!(!seen.is_empty());
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn renewal_racing_expiry_never_expires_the_extended_lease() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "lease".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    let action = |command, now_ms| ThreadCommand {
        actor: "worker".into(),
        idempotency_key: None,
        action: ThreadAction::Task { command, now_ms },
        ..create(WORK)
    };
    store
        .thread(BOARD, &action(TaskCommand::Claim { lease_ms: 100 }, 10))
        .await
        .unwrap();
    let renew = action(
        TaskCommand::Renew {
            epoch: 1,
            lease_ms: crate_time() + 60000,
        },
        109,
    );
    let mut interrupted = TaskQueue::open(&store).await.unwrap();
    interrupted.interrupt_at(board_runtime::tasks::TaskInterruption::AfterExpiryPlan);
    assert!(
        interrupted
            .tick(BOARD)
            .await
            .unwrap_err()
            .to_string()
            .contains("interrupted after expiry plan")
    );
    let barrier = tokio::sync::Barrier::new(2);
    let queue = TaskQueue::open(&store).await.unwrap();
    let (renewed, expired) = tokio::join!(
        async {
            barrier.wait().await;
            store.thread(BOARD, &renew).await
        },
        async {
            barrier.wait().await;
            queue.tick(BOARD).await
        }
    );
    expired.unwrap();
    let state = store.thread_state(BOARD, WORK).await.unwrap();
    assert_eq!(
        state.task().unwrap().status().as_str(),
        if renewed.is_ok() { "claimed" } else { "ready" }
    );
}

#[tokio::test]
async fn claim_poll_imports_an_idle_slot_and_recovers_a_legacy_winner_even_if_duration_now_overflows() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "legacy".into() },
        })
        .await
        .unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    let kv = js.get_key_value("board-task-needs").await.unwrap();
    let first = ClaimNext {
        actor: "a".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 1000,
        wait_ms: 0,
        idempotency_key: "i".into(),
    };
    let idle = format!("claim.{BOARD}.YQ.aQ");
    kv.put(
        &idle,
        serde_json::to_vec(&serde_json::json!({"request":first,"candidate":null,"won":false}))
            .unwrap()
            .into(),
    )
    .await
    .unwrap();
    assert!(queue.claim_next(BOARD, &first).await.unwrap().is_none());
    assert!(kv.get(&idle).await.unwrap().is_none());
    let req = ClaimNext {
        lease_ms: u64::MAX - 1,
        idempotency_key: "w".into(),
        ..first
    };
    let created = store.thread(BOARD, &create(WORK)).await.unwrap();
    let revision = created.state.root().unwrap().revision;
    let grant = ThreadCommand {
        actor: "a".into(),
        idempotency_key: Some("board.claim-next.w".into()),
        action: ThreadAction::ClaimReady {
            if_revision: revision,
            lease_ms: req.lease_ms,
            now_ms: 1,
        },
        ..create(WORK)
    };
    store.thread(BOARD, &grant).await.unwrap();
    let won = format!("claim.{BOARD}.YQ.dw");
    kv.put(
        &won,
        serde_json::to_vec(
            &serde_json::json!({"request":req,"candidate":{"thread":WORK,"revision":revision},"won":true}),
        )
        .unwrap()
        .into(),
    )
    .await
    .unwrap();
    let (id, state) = queue
        .claim_next(BOARD, &req)
        .await
        .expect("recover the stored grant")
        .expect("legacy winner");
    assert_eq!(id, WORK);
    assert_eq!(state.task().unwrap().attempts(), 1);
    assert!(kv.get(&won).await.unwrap().is_none());
}

#[tokio::test]
async fn legacy_graph_drain_distinguishes_obsolete_intents_from_matching_receipts() {
    for applied in [false, true] {
        let server = common::Server::start().await;
        let js = server.jetstream().await;
        let store = Store::open(js.clone()).await.unwrap();
        store
            .board(&BoardCommand {
                board_id: BOARD.into(),
                action: BoardAction::Create { name: "legacy".into() },
            })
            .await
            .unwrap();
        let first = store.thread(BOARD, &create(WORK)).await.unwrap();
        store.thread(BOARD, &create(REVIEW)).await.unwrap();
        let intent = set_needs(WORK, REVIEW);
        if applied {
            store.thread(BOARD, &intent).await.unwrap();
        } else {
            let other = ThreadCommand {
                action: ThreadAction::Task {
                    command: TaskCommand::Claim { lease_ms: 60000 },
                    now_ms: crate_time(),
                },
                idempotency_key: None,
                ..create(WORK)
            };
            store.thread(BOARD, &other).await.unwrap();
        }
        let key = format!("graph.{BOARD}");
        let kv = js.get_key_value("board-task-needs").await.unwrap();
        kv.put(
            &key,
            serde_json::to_vec(&serde_json::json!({"command":intent,"expected":first.stream_position.as_u64()}))
                .unwrap()
                .into(),
        )
        .await
        .unwrap();
        TaskQueue::open(&store).await.unwrap().tick(BOARD).await.unwrap();
        assert!(kv.get(&key).await.unwrap().is_none());
        assert_eq!(
            store
                .thread_state(BOARD, WORK)
                .await
                .unwrap()
                .task()
                .unwrap()
                .needs()
                .contains(&REVIEW.into()),
            applied
        );
    }
}

#[tokio::test]
async fn corrupt_legacy_graph_slot_does_not_block_tick_or_claim() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "legacy".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    let kv = js.get_key_value("board-task-needs").await.unwrap();
    let key = format!("graph.{BOARD}");
    let revision = kv.put(&key, "bad graph".into()).await.unwrap();
    let error = store.thread(BOARD, &set_needs(WORK, REVIEW)).await.unwrap_err();
    let intent = error
        .downcast_ref::<board_runtime::tasks::LegacyGraphIntentDecodeError>()
        .unwrap();
    assert_eq!((&intent.key, intent.revision), (&key, revision));
    let queue = TaskQueue::open(&store).await.unwrap();
    queue.tick(BOARD).await.unwrap();
    let req = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60000,
        wait_ms: 0,
        idempotency_key: "claim".into(),
    };
    assert_eq!(queue.claim_next(BOARD, &req).await.unwrap().unwrap().0, WORK);
    assert!(kv.get(&key).await.unwrap().is_some());
}

#[tokio::test]
async fn historical_replay_preserves_completed_dependent_and_its_proof() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "replay".into() },
        })
        .await
        .unwrap();
    store.thread(BOARD, &create(WORK)).await.unwrap();
    let mut source_position = 0;
    for command in [
        TaskCommand::Claim { lease_ms: 60000 },
        TaskCommand::Complete { epoch: 1 },
    ] {
        source_position = store
            .thread(BOARD, &task_action(WORK, command))
            .await
            .unwrap()
            .stream_position
            .as_u64();
    }
    let mut dependent = create(REVIEW);
    if let ThreadAction::CreateTask { needs, .. } = &mut dependent.action {
        needs.insert(WORK.into());
    }
    store.thread(BOARD, &dependent).await.unwrap();
    for command in [
        TaskCommand::DependencyChanged {
            dependency: WORK.into(),
            completed: true,
            observed_position: source_position,
        },
        TaskCommand::Claim { lease_ms: 60000 },
    ] {
        store.thread(BOARD, &task_action(REVIEW, command)).await.unwrap();
    }
    let made = store
        .thread(BOARD, &task_action(REVIEW, TaskCommand::Complete { epoch: 1 }))
        .await
        .unwrap();
    let proof = made.state.task().unwrap().completion.clone();
    assert!(proof.is_set());
    let queue = TaskQueue::open(&store).await.unwrap();
    queue.tick(BOARD).await.unwrap();
    let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
    let thread = format!("trogonai.board.v1.events.{BOARD}.thread.{REVIEW}");
    assert_eq!(
        stream.get_last_raw_message_by_subject(&thread).await.unwrap().sequence,
        made.stream_position.as_u64()
    );
    assert_eq!(
        store
            .thread_state(BOARD, REVIEW)
            .await
            .unwrap()
            .task()
            .unwrap()
            .completion,
        proof
    );
}

fn task_action(id: &str, command: TaskCommand) -> ThreadCommand {
    ThreadCommand {
        idempotency_key: None,
        action: ThreadAction::Task {
            command,
            now_ms: crate_time(),
        },
        ..create(id)
    }
}

#[tokio::test]
async fn equal_observation_fences_an_older_opposite_dependency_value() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create {
                name: "observations".into(),
            },
        })
        .await
        .unwrap();
    let older = store
        .thread(BOARD, &create(WORK))
        .await
        .unwrap()
        .stream_position
        .as_u64();
    let newer = store
        .thread(BOARD, &task_action(WORK, TaskCommand::Claim { lease_ms: 60000 }))
        .await
        .unwrap()
        .stream_position
        .as_u64();
    let mut dependent = create(REVIEW);
    if let ThreadAction::CreateTask { needs, .. } = &mut dependent.action {
        needs.insert(WORK.into());
    }
    let created = store.thread(BOARD, &dependent).await.unwrap();
    TaskQueue::open(&store).await.unwrap().tick(BOARD).await.unwrap();
    let state = store.thread_state(BOARD, REVIEW).await.unwrap();
    assert_eq!(state.task().unwrap().observed_positions.get(WORK), Some(&newer));
    assert_eq!(state.root().unwrap().revision, created.state.root().unwrap().revision);
    let stale = task_action(
        REVIEW,
        TaskCommand::DependencyChanged {
            dependency: WORK.into(),
            completed: true,
            observed_position: older,
        },
    );
    let rejection = store.thread(BOARD, &stale).await.unwrap_err();
    assert!(rejection.chain().any(|cause| matches!(
        cause.downcast_ref::<board_domain::thread::ThreadError>(),
        Some(board_domain::thread::ThreadError::NoChange)
    )));
    assert_eq!(store.thread_state(BOARD, REVIEW).await.unwrap(), state);
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn resumed_pin_starts_lease_at_dispatch() {
    resume_pin(false).await;
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn missing_candidate_can_be_replaced() {
    resume_pin(true).await;
}

#[cfg(feature = "test-support")]
async fn resume_pin(missing: bool) {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "resume".into() },
        })
        .await
        .unwrap();
    let created = store.thread(BOARD, &create(WORK)).await.unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    let req = ClaimNext {
        actor: "a".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 100,
        wait_ms: 0,
        idempotency_key: "k".into(),
    };
    let candidate =
        serde_json::json!({"thread":if missing {REVIEW} else {WORK},"revision":created.state.root().unwrap().revision});
    let kv = js.get_key_value("board-task-needs").await.unwrap();
    kv.put(
        format!("claim.{BOARD}.YQ.aw"),
        serde_json::to_vec(&serde_json::json!({"candidate":candidate,"won":false,"request":req}))
            .unwrap()
            .into(),
    )
    .await
    .unwrap();
    if !missing {
        let mut before = TaskQueue::open(&store).await.unwrap();
        // Pin a fresh request on the ready task, then let the pin age before resuming.
        kv.delete(format!("claim.{BOARD}.YQ.aw")).await.unwrap();
        before.interrupt_at(board_runtime::tasks::TaskInterruption::AfterPin);
        assert!(before.claim_next(BOARD, &req).await.is_err());
        let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
        let subject = format!("trogonai.board.v1.events.{BOARD}.task_claim.*");
        let record = stream
            .get_last_raw_message_by_subject(&subject)
            .await
            .expect("persisted claim pin");
        assert_eq!(
            record.headers.get("Trogon-Event-Type").map(|v| v.as_str()),
            Some("trogonai.board.tasks.v1.ClaimPinned")
        );
        let pin = <trogonai_proto::board::tasks::v1::ClaimPinned as buffa::Message>::decode_from_slice(&record.payload)
            .unwrap();
        assert_eq!(pin.thread, WORK);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    let dispatch = crate_time();
    let (id, state) = queue.claim_next(BOARD, &req).await.unwrap().unwrap();
    assert_eq!(id, WORK);
    let Some(board_domain::task::TaskStatusCase::Claimed(claimed)) = state.task().unwrap().status().case() else {
        panic!("expected live claim")
    };
    assert!(claimed.lease.as_option().unwrap().expires_at_ms >= dispatch + req.lease_ms);
}

#[tokio::test]
async fn reactor_imports_legacy_cursor_once_and_checkpoints_empty_ranges() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "cursor".into() },
        })
        .await
        .unwrap();
    let at = store
        .thread(BOARD, &create(WORK))
        .await
        .unwrap()
        .stream_position
        .as_u64();
    let queue = TaskQueue::open(&store).await.unwrap();
    let kv = js.get_key_value("board-task-needs").await.unwrap();
    let key = format!("v2.reactor.{BOARD}");
    kv.put(&key, at.to_string().into()).await.unwrap();
    queue.tick(BOARD).await.unwrap();
    kv.put(&key, "bad cursor".into()).await.unwrap();
    let latest = store
        .thread(BOARD, &create(REVIEW))
        .await
        .unwrap()
        .stream_position
        .as_u64();
    queue.tick(BOARD).await.unwrap();
    queue.tick(BOARD).await.unwrap();
    let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
    let subject = format!("trogonai.board.v1.events.{BOARD}.task_reactor.reactor");
    let first = stream
        .raw_message_builder()
        .sequence(1)
        .next_by_subject(subject.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        first.headers.get("Trogon-Event-Type").unwrap().as_str(),
        "trogonai.board.tasks.v1.ReactorCursorImported"
    );
    assert_eq!(
        <trogonai_proto::board::tasks::v1::ReactorCursorImported as buffa::Message>::decode_from_slice(&first.payload)
            .unwrap()
            .source_sequence,
        at
    );
    let checkpoint = stream
        .raw_message_builder()
        .sequence(first.sequence + 1)
        .next_by_subject(subject.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        checkpoint.headers.get("Trogon-Event-Type").unwrap().as_str(),
        "trogonai.board.tasks.v1.ReactionCheckpoint"
    );
    assert_eq!(
        <trogonai_proto::board::tasks::v1::ReactionCheckpoint as buffa::Message>::decode_from_slice(
            &checkpoint.payload
        )
        .unwrap()
        .source_sequence,
        latest
    );
    assert_eq!(
        stream.get_last_raw_message_by_subject(&subject).await.unwrap().sequence,
        checkpoint.sequence
    );
}

#[tokio::test]
async fn claim_poll_leaves_an_empty_queue_without_claim_subjects() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "idle".into() },
        })
        .await?;
    let queue = TaskQueue::open(&store).await?;
    let mut req = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 1000,
        wait_ms: 0,
        idempotency_key: "first".into(),
    };
    assert!(queue.claim_next(BOARD, &req).await?.is_none());
    req.idempotency_key = "second".into();
    assert!(queue.claim_next(BOARD, &req).await?.is_none());
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let message = stream
        .raw_message_builder()
        .sequence(1)
        .next_by_subject(format!("trogonai.board.v1.events.{BOARD}.task_claim.*"))
        .send()
        .await;
    assert!(matches!(message, Err(ref e) if e.kind() == stream::RawMessageErrorKind::NoMessageFound));
    Ok(())
}

#[tokio::test]
async fn fanout_plans_settle_every_dependent_across_pages() -> anyhow::Result<()> {
    use buffa::Message;
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "fanout".into() },
        })
        .await?;
    store.thread(BOARD, &create(WORK)).await?;
    let mut dependents = BTreeSet::new();
    for n in 0..65 {
        let id = format!("thr-{:026}", n + 20);
        let mut cmd = create(&id);
        if let ThreadAction::CreateTask { needs, .. } = &mut cmd.action {
            needs.insert(WORK.into());
        }
        store.thread(BOARD, &cmd).await?;
        dependents.insert(id);
    }
    let queue = TaskQueue::open(&store).await?;
    queue.tick(BOARD).await?;
    let mut source = 0;
    for command in [
        TaskCommand::Claim { lease_ms: 60000 },
        TaskCommand::Complete { epoch: 1 },
    ] {
        source = store
            .thread(
                BOARD,
                &ThreadCommand {
                    idempotency_key: None,
                    action: ThreadAction::Task {
                        command,
                        now_ms: crate_time(),
                    },
                    ..create(WORK)
                },
            )
            .await?
            .stream_position
            .as_u64();
    }
    queue.tick(BOARD).await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let subject = format!("trogonai.board.v1.events.{BOARD}.task_reactor.reactor");
    let mut next = 1;
    let mut pages = 0;
    let mut delivered = BTreeSet::new();
    loop {
        let raw = match stream
            .raw_message_builder()
            .sequence(next)
            .next_by_subject(subject.as_str())
            .send()
            .await
        {
            Ok(raw) => raw,
            Err(e) if e.kind() == stream::RawMessageErrorKind::NoMessageFound => break,
            Err(e) => return Err(e.into()),
        };
        next = raw.sequence + 1;
        if raw
            .headers
            .get("Trogon-Event-Type")
            .is_some_and(|v| v.as_str() == "trogonai.board.tasks.v1.ReactionPlanned")
        {
            let plan = trogonai_proto::board::tasks::v1::ReactionPlanned::decode_from_slice(&raw.payload)?;
            if plan.source_sequence == source {
                pages += 1;
                for target in plan.targets.into_iter().filter(|t| t.kind == "dependency") {
                    assert!(delivered.insert(target.thread));
                }
            }
        }
    }
    assert!(pages > 1, "completion used a single fanout plan");
    assert_eq!(delivered, dependents);
    Ok(())
}
