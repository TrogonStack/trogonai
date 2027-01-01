use super::super::{
    admission::{BatchAdmissionError, Cancellation},
    receipt_subject,
    test_hook::{AT, CRASH_AFTER_CLAIM, Point, READY_EVOLUTIONS},
};
use crate::reservation::{Reserved, message_identity, thread_identity};
use crate::{
    issues::{
        admission::TEST_ROOT,
        cloning::{CloneAssignments, CloneSource},
    },
    relationship_scope::OneBoard,
};
use board_domain::issue::{IssueStatus, NewIssue};
use board_domain::reservation::ClaimAction;
use board_domain::task::TaskCommand;
use board_domain::thread::ThreadAction;
use buffa::Message;
use sha2::Digest;
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Barrier;
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_board_threads_proto::threads::v1::{TaskBatchManifest, TaskBatchReservationAttempt};

use anyhow::{Context, Result};
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    thread::{Content, ThreadError, ThreadWrite},
};

use super::{ACCEPTED, CREATED, TROGON_EVENT_TYPE};
use crate::{
    Store,
    access::Caller,
    tasks::{PlanNeed, TaskQueue, VercelBatch, VercelBatchTask},
    test_support::Server,
};

const BOARD: &str = "brd_01jd0000000000000000000000";

async fn seed_staged_journal(store: &Store, subject: &str, actor: &str, records: Vec<(&str, Vec<u8>)>) -> Result<()> {
    for (kind, bytes) in records {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Nats-Msg-Id", UuidV7Generator.now_v7().to_string());
        headers.insert(TROGON_EVENT_TYPE, kind);
        headers.insert("Trogon-Header-actor", actor);
        store
            .js
            .publish_with_headers(subject.to_owned(), headers, bytes.into())
            .await?
            .await?;
    }
    Ok(())
}

async fn start() -> Result<(Server, Store, Caller)> {
    start_on(Server::start().await).await
}

async fn start_restartable() -> Result<(Server, Store, Caller)> {
    start_on(Server::start_restartable().await).await
}

async fn start_on(server: Server) -> Result<(Server, Store, Caller)> {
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
    let (server, store, caller) = start_restartable().await?;
    let subject = store
        .accept_vercel_batch(BOARD, &caller, batch(None, "unkeyed")?)
        .await?;
    let decision = store.batch_decision(&subject).await?.context("missing acceptance")?;
    assert!(!decision.complete);
    let item = &decision.manifest.items[0];
    let command = super::super::item_command(item, &decision.manifest.channel, None);
    let first =
        board_domain::thread::ThreadState::default().decide(&ThreadWrite::new(&command, store.live_run_details)?)?;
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
    let observation = store
        .stream()
        .get_first_raw_message_by_subject(&first_subject, first_position + 1)
        .await?;
    assert_eq!(
        observation.headers.get(TROGON_EVENT_TYPE).map(|v| v.as_str()),
        Some("trogonai.board.threads.v1.TaskDependencyChangedEvent")
    );
    assert_eq!(
        store
            .stream()
            .get_last_raw_message_by_subject(&first_subject)
            .await?
            .sequence,
        observation.sequence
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

fn reservation_attempt() -> TaskBatchReservationAttempt {
    TaskBatchReservationAttempt {
        plan_inputs: Default::default(),
        attempt_id: "first".into(),
        deadline_ms: 10,
        manifest: TaskBatchManifest {
            chunk_count: None,
            plan_digest: Some(vec![0; 32]),
            items: Vec::new(),
            request: "request".into(),
            channel: "dev/batch".into(),
            thread_ids: vec![
                "thr_01jd0000000000000000000001".into(),
                "thr_01jd0000000000000000000002".into(),
            ],
            reservation_attempt_id: Some("first".into()),
        }
        .into(),
    }
}

/// A live attempt that another admission of `batch(Some("race"), "request")` adopts, with that plan's digest.
async fn racing_attempt(store: &Store, caller: &Caller) -> Result<TaskBatchReservationAttempt> {
    let input = batch(Some("race"), "request")?;
    let keys = input
        .tasks
        .iter()
        .enumerate()
        .filter_map(|(i, task)| task.key.as_deref().map(|key| (key, i)))
        .collect();
    let mut attempt = reservation_attempt();
    attempt.deadline_ms = crate::clock::clock_ms()? + super::super::ADMISSION_TIMEOUT_MS;
    let items = store
        .validated_batch_items(BOARD, caller, &input, &keys, &attempt.manifest)
        .await?;
    let plan = trogonai_board_threads_proto::threads::v1::BatchItemPlan { items };
    attempt
        .manifest
        .as_option_mut()
        .context("attempt manifest")?
        .plan_digest = Some(sha2::Sha256::digest(plan.encode_to_vec()).to_vec());
    Ok(attempt)
}

#[tokio::test]
async fn batch_acceptance_and_expiry_order_on_the_batch_subject() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("race"))?;
    let attempt = racing_attempt(&store, &caller).await?;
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
                .cancel_batch_attempt(BOARD, &subject, &attempt, Cancellation::ExpiredAt(attempt.deadline_ms))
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
    let attempt = racing_attempt(&store, &caller).await?;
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
                .transfer_claim(BOARD, &key, "source/root", "transfer", ClaimAction::Acquire)
                .await
        }
    );
    match transfer? {
        Reserved::Acquired | Reserved::Held => {
            assert!(matches!(
                batch_result.unwrap_err().downcast_ref::<BatchAdmissionError>(),
                Some(BatchAdmissionError::Taken)
            ));
            assert_eq!(
                store
                    .transfer_claim(BOARD, &key, "source/root", "transfer", ClaimAction::Acquire)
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
                .transfer_claim(BOARD, &key, id, &owner, ClaimAction::Acquire)
                .await
        }
    );
    recovered?;
    assert!(store.batch_attempt(&subject).await?.unwrap().1);
    assert!(
        store
            .transfer_claim(BOARD, &key, id, &owner, ClaimAction::Acquire)
            .await
            .is_err()
    );
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, "other", "later", ClaimAction::Acquire)
            .await?,
        Reserved::Held
    );
    store
        .cancel_batch_attempt(BOARD, &subject, &attempt, Cancellation::ExpiredAt(10))
        .await?;
    assert_eq!(
        store
            .transfer_claim(BOARD, &key, "other", "later", ClaimAction::Acquire)
            .await?,
        Reserved::Held
    );
    Ok(())
}

#[tokio::test]
async fn issue_or_clone_admission_racing_batch_admission_materializes_one_root() -> Result<()> {
    for cloning in [false, true] {
        let (_server, store, caller) = start().await?;
        let data = NewIssue {
            tenant: Default::default(),
            title: "source".into(),
            channel: "dev/batch".parse()?,
            status: IssueStatus::Backlog,
            body: String::new(),
            labels: Default::default(),
            assignees: Default::default(),
            issue_type: None,
            milestone: None,
            fields: Default::default(),
        };
        let source = store.create_issue(BOARD, &caller, data.clone(), None).await?;
        let reference = CloneSource {
            board: BOARD.into(),
            id: source.id,
            revision: source.revision,
        };
        let assignments = CloneAssignments {
            default_status: false,
            candidates: BTreeMap::new(),
        };
        let callers = OneBoard {
            board: BOARD,
            caller: &caller,
        };
        let mut input = batch(Some("root-race"), "root-race")?;
        input.tasks.remove(0);
        let barrier = Barrier::new(2);
        let root = "thr_01jd000000brd0000000000000";
        let (native, batch) = TEST_ROOT
            .scope(root.into(), async {
                tokio::join!(
                    async {
                        barrier.wait().await;
                        if cloning {
                            store
                                .clone_issue(BOARD, &callers, reference, data, assignments, "clone")
                                .await
                        } else {
                            store.create_issue(BOARD, &caller, data, Some("native")).await
                        }
                    },
                    async {
                        barrier.wait().await;
                        store.create_vercel_batch(BOARD, &caller, input).await
                    }
                )
            })
            .await;
        assert_ne!(
            native.is_ok(),
            batch.is_ok(),
            "native {native:?}, batch {:?}",
            batch.as_ref().err()
        );
        let state = store.thread_state(BOARD, root).await?;
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.task().is_some(), batch.is_ok());
        match (native, batch) {
            (Err(error), Ok(_)) => assert!(matches!(
                error.downcast_ref::<crate::issues::admission::RootError>(),
                Some(crate::issues::admission::RootError::Taken)
            )),
            (Ok(_), Err(error)) => assert!(matches!(
                error.downcast_ref::<BatchAdmissionError>(),
                Some(BatchAdmissionError::Taken)
            )),
            _ => unreachable!(),
        }
    }
    Ok(())
}

#[tokio::test]
async fn interrupted_batch_plan_resumes_after_first_chunk() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let large_batch = || -> Result<VercelBatch> {
        let mut input = batch(Some("chunked"), "chunked")?;
        for item in &mut input.tasks {
            item.content.markdown = "x".repeat(300 * 1024);
        }
        Ok(input)
    };
    let result = super::super::test_hook::CRASH_AFTER_CHUNK
        .scope(1, store.create_vercel_batch(BOARD, &caller, large_batch()?))
        .await;
    assert!(
        result
            .err()
            .is_some_and(|e| e.to_string().contains("interrupted after batch plan chunk"))
    );
    let subject = receipt_subject(BOARD, &caller.actor(), Some("chunked"))?;
    let (prior, _) = store.batch_attempt(&subject).await?.unwrap();
    let receipt = store.create_vercel_batch(BOARD, &caller, large_batch()?).await?;
    assert_eq!(receipt.threads, prior.manifest.thread_ids);
    for id in receipt.threads {
        assert!(store.thread_state(BOARD, &id).await?.task().is_some());
    }
    Ok(())
}

#[tokio::test]
async fn accepted_batch_recovers_before_the_first_thread() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = store
        .accept_vercel_batch(BOARD, &caller, batch(None, "accepted")?)
        .await?;
    let accepted = store.batch_decision(&subject).await?.unwrap();
    for id in &accepted.manifest.thread_ids {
        assert!(store.thread_state(BOARD, id).await?.root().is_none());
    }
    TaskQueue::open(&store).await?.tick(BOARD).await?;
    assert!(store.batch_decision(&subject).await?.unwrap().complete);
    Ok(())
}

#[tokio::test]
async fn accepted_batch_resumes_from_first_item_without_a_ready_record() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = store.accept_vercel_batch(BOARD, &caller, batch(None, "ready")?).await?;
    let interrupted = super::super::test_hook::CRASH_AFTER_READY
        .scope(1, store.finish_batch(BOARD, &subject))
        .await;
    assert!(interrupted.is_err());
    let decision = store.batch_decision(&subject).await?.unwrap();
    assert_eq!(decision.ready, 1);
    let first = &decision.manifest.thread_ids[0];
    let prior = store.observe_thread(BOARD, first).await?.position;
    assert!(prior.is_some());
    assert!(
        store
            .observe_thread(BOARD, &decision.manifest.thread_ids[1])
            .await?
            .position
            .is_none()
    );
    store.finish_batch(BOARD, &subject).await?;
    assert_eq!(store.observe_thread(BOARD, first).await?.position, prior);
    assert!(store.batch_decision(&subject).await?.unwrap().complete);
    Ok(())
}

#[tokio::test]
async fn poisoned_batch_does_not_block_healthy_batch_or_task_rows() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let poison = receipt_subject(BOARD, &caller.actor(), Some("poison"))?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(TROGON_EVENT_TYPE, super::RESERVATIONS_CANCELLED);
    store
        .js
        .publish_with_headers(poison, headers, vec![0xff].into())
        .await?
        .await?;
    let healthy = store
        .accept_vercel_batch(BOARD, &caller, batch(None, "healthy")?)
        .await?;
    let accepted = store.batch_decision(&healthy).await?.unwrap().sequence;
    let queue = TaskQueue::open(&store).await?;
    let result = queue.tick(BOARD).await;
    assert!(result.is_ok(), "a corrupt journal stopped the board tick: {result:?}");
    let saved = queue.needs.get(format!("batch-recovery.{BOARD}")).await?.unwrap();
    assert!(u64::from_be_bytes(saved.as_ref().try_into()?) >= accepted);
    let decision = store.batch_decision(&healthy).await?.unwrap();
    assert!(decision.complete);
    for thread in decision.manifest.thread_ids {
        assert!(queue.needs.get(format!("v2.task.{BOARD}.{thread}")).await?.is_some());
    }
    Ok(())
}

#[tokio::test]
async fn transient_batch_failure_retries_after_healthy_batch_and_task_rows_advance() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let retry = store.accept_vercel_batch(BOARD, &caller, batch(None, "retry")?).await?;
    let mut single = batch(None, "healthy")?;
    single.tasks.remove(0);
    let healthy = store.accept_vercel_batch(BOARD, &caller, single).await?;
    let queue = TaskQueue::open(&store).await?;
    super::super::test_hook::CRASH_AFTER_READY
        .scope(2, queue.tick(BOARD))
        .await?;
    let pending = store.batch_decision(&retry).await?.unwrap();
    assert!(!pending.complete);
    let saved = queue.needs.get(format!("batch-recovery.{BOARD}")).await?.unwrap();
    assert_eq!(u64::from_be_bytes(saved.as_ref().try_into()?), pending.sequence - 1);
    let done = store.batch_decision(&healthy).await?.unwrap();
    assert!(done.complete);
    assert!(
        queue
            .needs
            .get(format!("v2.task.{BOARD}.{}", done.manifest.thread_ids[0]))
            .await?
            .is_some()
    );
    queue.tick(BOARD).await?;
    assert!(store.batch_decision(&retry).await?.unwrap().complete);
    Ok(())
}

#[tokio::test]
async fn unreadable_batch_cursor_does_not_block_task_rows() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let receipt = store
        .create_vercel_batch(BOARD, &caller, batch(None, "project")?)
        .await?;
    let queue = TaskQueue::open(&store).await?;
    let cursor = format!("batch-recovery.{BOARD}");
    queue.needs.put(&cursor, vec![0xff].into()).await?;
    queue.tick(BOARD).await?;
    for thread in receipt.threads {
        assert!(queue.needs.get(format!("v2.task.{BOARD}.{thread}")).await?.is_some());
    }
    assert_eq!(queue.needs.get(cursor).await?.unwrap().as_ref(), &[0xff]);
    Ok(())
}

#[tokio::test]
async fn batch_dependency_decode_failure_retains_recovery_cursor() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = store.accept_vercel_batch(BOARD, &caller, batch(None, "retry")?).await?;
    let accepted = store.batch_decision(&subject).await?.unwrap().sequence;
    seed_staged_journal(
        &store,
        &format!("trogonai.board.v1.events.{BOARD}.issue.issues"),
        &caller.actor(),
        vec![("issue.deleted", vec![0xff])],
    )
    .await?;
    let queue = TaskQueue::open(&store).await?;
    queue.recover_vercel_batches(BOARD).await?;
    let saved = queue.needs.get(format!("batch-recovery.{BOARD}")).await?.unwrap();
    assert_eq!(u64::from_be_bytes(saved.as_ref().try_into()?), accepted - 1);
    Ok(())
}

#[tokio::test]
async fn deleted_batch_item_creation_receipt_finishes_the_batch() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = store
        .accept_vercel_batch(BOARD, &caller, batch(None, "deleted")?)
        .await?;
    let decision = store.batch_decision(&subject).await?.unwrap();
    let item = &decision.manifest.items[0];
    let hash = subject.rsplit('.').next().unwrap();
    let key = format!("board.task-batch.{hash}.{}", item.request_key);
    let command = super::super::item_command(item, &decision.manifest.channel, Some(key));
    store
        .execute_thread_command(
            BOARD,
            &ThreadWrite::new(&command, store.live_run_details)?,
            None,
            Some(&item.actor),
            crate::connector_write::ConnectorWriteIds::default(),
        )
        .await?;
    store
        .js
        .publish(
            format!("trogonai.board.v1.events.{BOARD}.issue_deleted.{}", item.thread_id),
            Vec::new().into(),
        )
        .await?
        .await?;
    let receipt = store.finish_batch(BOARD, &subject).await;
    assert!(
        receipt.is_ok(),
        "creation receipt must survive deletion: {receipt:?}",
        receipt = receipt.as_ref().err()
    );
    assert!(store.batch_decision(&subject).await?.unwrap().complete);
    Ok(())
}

#[tokio::test]
async fn differing_partial_batch_plan_preserves_original_attempt() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let input = |body: &str| -> Result<VercelBatch> {
        let mut input = batch(Some("partial"), "partial")?;
        for item in &mut input.tasks {
            item.content.markdown = body.repeat(300 * 1024);
        }
        Ok(input)
    };
    let interrupted = super::super::test_hook::CRASH_AFTER_CHUNK
        .scope(1, store.create_vercel_batch(BOARD, &caller, input("x")?))
        .await;
    assert!(interrupted.is_err());
    let subject = receipt_subject(BOARD, &caller.actor(), Some("partial"))?;
    let prior = store.batch_attempt(&subject).await?;
    let error = store
        .create_vercel_batch(BOARD, &caller, input("y")?)
        .await
        .err()
        .context("expected a live plan conflict")?;
    assert!(matches!(
        error.downcast_ref::<ThreadError>(),
        Some(ThreadError::KeyConflict)
    ));
    assert_eq!(store.batch_attempt(&subject).await?, prior);
    let receipt = store.create_vercel_batch(BOARD, &caller, input("x")?).await?;
    assert_eq!(receipt.threads.len(), 2);
    Ok(())
}

#[tokio::test]
async fn differing_partial_batch_plan_after_expiry_uses_new_chunks() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("expired"))?;
    let mut prior = reservation_attempt();
    prior.manifest.as_option_mut().unwrap().plan_digest = Some(vec![1; 32]);
    store.start_batch_attempt(BOARD, &subject, &prior).await?;
    let chunk = trogonai_board_threads_proto::threads::v1::BatchItemPlanChunkRecorded {
        attempt_id: prior.attempt_id.clone(),
        index: 0,
        plan_fragment: vec![1],
    };
    seed_staged_journal(
        &store,
        &subject,
        &caller.actor(),
        vec![(super::CHUNK, chunk.encode_to_vec())],
    )
    .await?;
    let mut input = batch(Some("expired"), "request")?;
    for item in &mut input.tasks {
        item.content.markdown = "y".repeat(300 * 1024);
    }
    let receipt = store.create_vercel_batch(BOARD, &caller, input).await;
    assert!(
        receipt.is_ok(),
        "expired attempt prevented retry: {:?}",
        receipt.as_ref().err()
    );
    let accepted = store.batch_decision(&subject).await?.unwrap().manifest;
    assert_ne!(accepted.reservation_attempt_id, Some(prior.attempt_id));
    assert!(accepted.chunk_count.is_some_and(|count| count > 1));
    Ok(())
}

#[tokio::test]
async fn a_batch_without_its_item_plan_leaves_channel_uncreated() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("missing-plan"))?;
    let manifest = TaskBatchManifest {
        channel: "unused".into(),
        thread_ids: vec!["thr_01jd0000000000000000000001".into()],
        ..Default::default()
    };
    let channel = manifest.channel.parse()?;
    seed_staged_journal(
        &store,
        &subject,
        &caller.actor(),
        vec![(ACCEPTED, manifest.encode_to_vec())],
    )
    .await?;
    let result = store.finish_batch(BOARD, &subject).await;
    assert!(result.is_err());
    assert!(!store.board_state(BOARD).await?.channels().contains(&channel));
    Ok(())
}

#[tokio::test]
async fn ready_prefix_rejects_a_gap_before_materialization() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let subject = store
        .accept_vercel_batch(BOARD, &caller, batch(None, "ready-gap")?)
        .await?;
    let decision = store.batch_decision(&subject).await?.context("accepted batch")?;
    let ready = trogonai_board_threads_proto::threads::v1::BatchThreadReady {
        index: 1,
        thread: decision.manifest.thread_ids[1].clone(),
    };
    seed_staged_journal(
        &store,
        &subject,
        &caller.actor(),
        vec![(super::READY, ready.encode_to_vec())],
    )
    .await?;
    let decision = store.batch_decision(&subject).await;
    assert!(matches!(decision, Err(ref error) if error.is::<super::InvalidBatchJournalError>()));
    Ok(())
}

async fn prerequisite(store: &Store, caller: &Caller) -> Result<String> {
    let issue = store
        .create_issue(
            BOARD,
            caller,
            NewIssue {
                title: "prerequisite".into(),
                channel: "dev/batch".parse()?,
                tenant: Default::default(),
                body: String::new(),
                status: IssueStatus::Todo,
                labels: Default::default(),
                assignees: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
            },
            None,
        )
        .await?;
    store
        .write_message(
            BOARD,
            caller,
            &issue.thread_id,
            None,
            board_domain::thread::ThreadAction::AttachTask,
        )
        .await?;
    Ok(issue.thread_id)
}

async fn complete_prerequisite(store: &Store, caller: &Caller, thread: &str) -> Result<()> {
    for command in [
        TaskCommand::Claim { lease_ms: 60_000 },
        TaskCommand::Complete { epoch: 1 },
    ] {
        store
            .write_message(
                BOARD,
                caller,
                thread,
                None,
                ThreadAction::Task {
                    command,
                    now_ms: crate::clock::clock_ms()?,
                },
            )
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn chunk_retry_after_prerequisite_completion_preserves_attempt() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let need = prerequisite(&store, &caller).await?;
    let input = || -> Result<VercelBatch> {
        let mut input = batch(Some("resume"), "resume")?;
        input.tasks[0].needs = vec![PlanNeed::ThreadId(need.clone())];
        for item in &mut input.tasks {
            item.content.markdown = "x".repeat(300 * 1024);
        }
        Ok(input)
    };
    let crash = super::super::test_hook::CRASH_AFTER_CHUNK
        .scope(1, store.create_vercel_batch(BOARD, &caller, input()?))
        .await;
    assert!(crash.is_err_and(|e| e.to_string().contains("interrupted after batch plan chunk")));
    complete_prerequisite(&store, &caller, &need).await?;
    let subject = receipt_subject(BOARD, &caller.actor(), Some("resume"))?;
    let (prior, _) = store.batch_attempt(&subject).await?.context("held attempt")?;
    let retry = store.create_vercel_batch(BOARD, &caller, input()?).await;
    assert!(retry.is_ok(), "retry failed: {:?}", retry.as_ref().err());
    assert_eq!(retry?.threads, prior.manifest.thread_ids);
    Ok(())
}

#[tokio::test]
async fn attached_batch_task_observes_already_processed_completion() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let need = prerequisite(&store, &caller).await?;
    let mut input = batch(None, "attach")?;
    input.tasks[0].needs = vec![PlanNeed::ThreadId(need.clone())];
    let subject = store.accept_vercel_batch(BOARD, &caller, input).await?;
    complete_prerequisite(&store, &caller, &need).await?;
    let queue = TaskQueue::open(&store).await?;
    queue.tick_rows(BOARD).await?;
    let receipt = store
        .finish_batch(BOARD, &subject)
        .await?
        .context("materialized batch")?;
    queue.tick(BOARD).await?;
    let state = store.thread_state(BOARD, &receipt.threads[0]).await?;
    assert!(state.task().context("attached task")?.completed_needs().contains(&need));
    Ok(())
}

#[tokio::test]
async fn materialization_folds_ready_events_linearly() -> Result<()> {
    let (_server, store, caller) = start().await?;
    let mut input = batch(None, "progress")?;
    input.tasks.clear();
    for i in 0..12 {
        let mut task = batch(None, "progress")?.tasks.pop().context("work item")?;
        task.key = Some(format!("work-{i}"));
        input.tasks.push(task);
    }
    let subject = store.accept_vercel_batch(BOARD, &caller, input).await?;
    let count = READY_EVOLUTIONS
        .scope(std::cell::Cell::new(0), async {
            store.finish_batch(BOARD, &subject).await?;
            anyhow::Ok(READY_EVOLUTIONS.with(std::cell::Cell::get))
        })
        .await?;
    assert!(count <= 24, "folded {count} readiness events for 12 items");
    Ok(())
}
