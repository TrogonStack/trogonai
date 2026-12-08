use super::super::{
    admission::{BatchAdmissionError, Cancellation},
    receipt_subject,
    test_hook::{AT, CRASH_AFTER_CLAIM, Point},
};
use crate::reservation::{Reserved, message_identity, thread_identity};
use board_domain::reservation::ClaimAction;
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Barrier;
use trogonai_proto::board::threads::v1::{TaskBatchManifest, TaskBatchReservationAttempt};

use anyhow::{Context, Result};
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    thread::{Content, ThreadError},
};

use super::{ACCEPTED, CREATED, TROGON_EVENT_TYPE};
use crate::{
    Store,
    access::Caller,
    tasks::{PlanNeed, TaskQueue, VercelBatch, VercelBatchTask},
    test_support::Server,
};

const BOARD: &str = "brd-01jd0000000000000000000000";

async fn start() -> Result<(Server, Store, Caller)> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let caller = Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person("planner".to_owned().try_into()?),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
    };
    store
        .mutate_board(BOARD, &caller, BoardAction::Create { name: "Plans".into() })
        .await?;
    Ok((server, store, caller))
}

fn batch(id: Option<&str>, request: &str) -> Result<VercelBatch> {
    let task = |name: &str, needs| VercelBatchTask {
        key: Some(name.into()),
        content: Content {
            markdown: name.into(),
            ..Default::default()
        },
        labels: Default::default(),
        needs,
        assignee: None,
        no_sync: false,
        attachments: Default::default(),
    };
    Ok(VercelBatch {
        channel: "dev/batch".parse()?,
        id: id.map(str::to_owned),
        request: request.into(),
        tasks: vec![
            task("review", vec![PlanNeed::Key("work".into())]),
            task("work", Vec::new()),
        ],
    })
}

#[tokio::test]
async fn unkeyed_task_batch_recovers_after_one_thread_and_broker_restart() -> Result<()> {
    let (server, store, caller) = start().await?;
    let subject = store
        .accept_vercel_batch(BOARD, &caller, batch(None, "unkeyed")?)
        .await?;
    let decision = store.batch_decision(&subject).await?.context("missing acceptance")?;
    assert!(!decision.complete);
    let staged = store.batch_thread_events(&subject, &decision).await?;
    let first = staged
        .chunk_by(|a, b| a.thread_id == b.thread_id)
        .next()
        .context("no staged task")?;
    assert_eq!(first[0].thread_id, decision.manifest.thread_ids[0]);
    let info = store.stream().get_info().await?;
    let original = info.config;
    let mut limited = original.clone();
    limited.discard = async_nats::jetstream::stream::DiscardPolicy::New;
    limited.max_messages = i64::try_from(info.state.messages)? + 1 + i64::try_from(first.len())?;
    server.jetstream().await.update_stream(limited).await?;
    assert!(store.finish_batch(BOARD, &subject).await.is_err());
    assert!(
        !store
            .batch_decision(&subject)
            .await?
            .context("missing interrupted batch")?
            .complete
    );
    let first_subject = format!("trogonai.board.v1.events.{BOARD}.thread.{}", first[0].thread_id);
    let first_position = store
        .stream()
        .get_last_raw_message_by_subject(&first_subject)
        .await?
        .sequence;
    drop(store);
    let server = server.restart().await;
    let js = server.jetstream().await;
    js.update_stream(original).await?;
    let store = Store::open(js).await?;
    TaskQueue::open(&store).await?.tick(BOARD).await?;
    let record = store.stream().get_last_raw_message_by_subject(&subject).await?;
    assert_eq!(
        record.headers.get(TROGON_EVENT_TYPE).map(|v| v.as_str()),
        Some(CREATED),
        "maintenance must finish accepted work without a client retry"
    );
    assert_eq!(
        store
            .stream()
            .get_last_raw_message_by_subject(&first_subject)
            .await?
            .sequence,
        first_position
    );
    for (id, text) in decision.manifest.thread_ids.iter().zip(["review", "work"]) {
        let state = store.thread_state(BOARD, id).await?;
        assert_eq!(
            state
                .root()
                .context("missing task root")?
                .content
                .as_option()
                .context("missing content")?
                .markdown,
            text
        );
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_task_batch_requests_share_one_decision_and_one_subject_per_append() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let a = batch(Some("same"), "a")?;
    let b = batch(Some("same"), "a")?;
    let c = batch(Some("same"), "different")?;
    let (first, second) = tokio::join!(
        store.create_vercel_batch(BOARD, &caller, a),
        store.create_vercel_batch(BOARD, &caller, b)
    );
    let receipt = first?;
    assert_eq!(receipt.threads, second?.threads);
    let keyed = store
        .vercel_batch_receipt(BOARD, &caller, "same")
        .await?
        .context("missing receipt")?;
    assert_eq!(keyed.threads, receipt.threads);
    let error = store
        .create_vercel_batch(BOARD, &caller, c)
        .await
        .err()
        .context("conflicting batch was accepted")?;
    assert_eq!(error.downcast_ref::<ThreadError>(), Some(&ThreadError::KeyConflict));
    let info = store.stream().get_info().await?;
    let mut batches = BTreeMap::new();
    let mut decisions = Vec::new();
    for sequence in info.state.first_sequence..=info.state.last_sequence {
        let message = store.stream().get_raw_message(sequence).await?;
        if let Some(id) = message.headers.get("Nats-Batch-Id") {
            let subject = batches.entry(id.to_string()).or_insert_with(|| message.subject.clone());
            assert_eq!(subject, &message.subject);
        }
        if let Some(kind) = message.headers.get(TROGON_EVENT_TYPE)
            && matches!(kind.as_str(), ACCEPTED | CREATED)
        {
            decisions.push(kind.to_string());
        }
    }
    assert!(batches.len() >= 4, "expected independent journal and thread appends");
    assert_eq!(decisions, [ACCEPTED, CREATED]);
    Ok(())
}

#[tokio::test]
async fn hundred_task_batch_keeps_each_journal_record_within_the_broker_payload_limit() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let mut input = batch(Some("large"), "large")?;
    input.tasks = (0..100)
        .map(|_| VercelBatchTask {
            key: None,
            content: Content {
                markdown: "x".repeat(12 * 1024),
                ..Default::default()
            },
            labels: Default::default(),
            needs: Vec::new(),
            assignee: None,
            no_sync: false,
            attachments: Default::default(),
        })
        .collect();
    let receipt = store.create_vercel_batch(BOARD, &caller, input).await?;
    assert_eq!(receipt.threads.len(), 100);
    let last = receipt.threads.last().context("empty receipt")?;
    assert!(store.thread_state(BOARD, last).await?.task().is_some());
    Ok(())
}

#[tokio::test]
async fn task_batch_creates_threads_in_the_order_the_caller_gave() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let receipt = store
        .create_vercel_batch(BOARD, &caller, batch(Some("ordered"), "ordered")?)
        .await?;
    let mut created = Vec::new();
    for thread in &receipt.threads {
        let subject = format!("trogonai.board.v1.events.{BOARD}.thread.{thread}");
        created.push(
            store
                .stream()
                .get_first_raw_message_by_subject(&subject, 1)
                .await?
                .sequence,
        );
    }
    assert!(
        created.is_sorted(),
        "a task that needs a later one must still be listed first: {created:?}"
    );
    Ok(())
}

#[test]
fn deployed_completed_batch_receipt_retains_its_thread_ids() -> Result<()> {
    let manifest = super::decode_manifest(CREATED, include_bytes!("../fixtures/task.batch_created.json"))?;
    assert_eq!(manifest.channel, "dev");
    assert_eq!(manifest.request, "request-1");
    assert_eq!(manifest.thread_ids, ["thr-1", "thr-2"]);
    Ok(())
}

fn reservation_attempt() -> TaskBatchReservationAttempt {
    TaskBatchReservationAttempt {
        attempt_id: "first".into(),
        deadline_ms: 10,
        manifest: TaskBatchManifest {
            request: "request".into(),
            channel: "dev/batch".into(),
            thread_ids: vec![
                "thr-01jd0000000000000000000001".into(),
                "thr-01jd0000000000000000000002".into(),
            ],
            reservation_attempt_id: Some("first".into()),
        }
        .into(),
    }
}

#[tokio::test]
async fn batch_acceptance_and_expiry_order_on_the_batch_subject() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("race"))?;
    let attempt = reservation_attempt();
    store.start_batch_attempt(BOARD, &subject, &attempt).await?;
    let barrier = Arc::new(Barrier::new(2));
    let (accepted, cancelled) = tokio::join!(
        AT.scope(
            (Point::Accept, barrier.clone()),
            store.accept_vercel_batch(BOARD, &caller, batch(Some("race"), "request")?)
        ),
        async {
            barrier.wait().await;
            store
                .cancel_batch_attempt(BOARD, &subject, &attempt, Cancellation::ExpiredAt(10))
                .await
        }
    );
    cancelled?;
    if store.batch_decision(&subject).await?.is_some() {
        assert_eq!(accepted?, subject);
        assert_eq!(
            store.finish_batch(BOARD, &subject).await?.unwrap().threads,
            attempt.manifest.thread_ids
        );
    } else {
        assert!(matches!(
            accepted.unwrap_err().downcast_ref::<BatchAdmissionError>(),
            Some(BatchAdmissionError::Cancelled)
        ));
        assert!(store.batch_attempt(&subject).await?.unwrap().1);
    }
    Ok(())
}

#[tokio::test]
async fn batch_admission_and_transfer_compete_for_the_same_root() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("race"))?;
    let attempt = reservation_attempt();
    store.start_batch_attempt(BOARD, &subject, &attempt).await?;
    let root = &attempt.manifest.thread_ids[0];
    let key = thread_identity(root)?;
    let barrier = Arc::new(Barrier::new(2));
    let (batch_result, transfer) = tokio::join!(
        AT.scope(
            (Point::Acquire, barrier.clone()),
            store.accept_vercel_batch(BOARD, &caller, batch(Some("race"), "request")?)
        ),
        async {
            barrier.wait().await;
            store
                .transfer_claim(BOARD, &key, "source/root", "transfer", ClaimAction::Acquire, None)
                .await
        }
    );
    match transfer? {
        Reserved::Held => {
            assert!(matches!(
                batch_result.unwrap_err().downcast_ref::<BatchAdmissionError>(),
                Some(BatchAdmissionError::Taken)
            ));
            assert_eq!(
                store
                    .transfer_claim(BOARD, &key, "source/root", "transfer", ClaimAction::Acquire, None)
                    .await?,
                Reserved::Held
            );
        }
        Reserved::Taken { .. } => {
            assert_eq!(batch_result?, subject);
            assert_eq!(
                store.finish_batch(BOARD, &subject).await?.unwrap().threads,
                attempt.manifest.thread_ids
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn recovery_after_first_claim_cancels_late_claims_without_touching_foreign_owners() -> Result<()> {
    let (server, store, caller) = start().await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("restart"))?;
    let attempt = reservation_attempt();
    store.start_batch_attempt(BOARD, &subject, &attempt).await?;
    let error = CRASH_AFTER_CLAIM
        .scope((), store.batch_claims(BOARD, &subject, &attempt, ClaimAction::Acquire))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("simulated crash"));
    drop(store);
    let store = Store::open(server.jetstream().await).await?;
    let barrier = Barrier::new(2);
    let id = &attempt.manifest.thread_ids[0];
    let key = message_identity(id)?;
    let owner = format!("{subject}/{}", attempt.attempt_id);
    let (recovered, _) = tokio::join!(
        async {
            barrier.wait().await;
            TaskQueue::open(&store).await?.tick(BOARD).await
        },
        async {
            barrier.wait().await;
            store
                .transfer_claim(BOARD, &key, id, &owner, ClaimAction::Acquire, None)
                .await
        }
    );
    recovered?;
    assert!(store.batch_attempt(&subject).await?.unwrap().1);
    assert!(
        store
            .transfer_claim(BOARD, &key, id, &owner, ClaimAction::Acquire, None)
            .await
            .is_err()
    );
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, "other", "later", ClaimAction::Acquire, None)
            .await?,
        Reserved::Held
    );
    store
        .cancel_batch_attempt(BOARD, &subject, &attempt, Cancellation::ExpiredAt(10))
        .await?;
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, "other", "later", ClaimAction::Acquire, None)
            .await?,
        Reserved::Held
    );
    Ok(())
}
