#![allow(clippy::expect_used)]
//! Public worker-inbox replay without execution or queue consumption.

#[path = "support/reconnect_host.rs"]
mod host;

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_executor::block_on;
use trogonai_harness_acp::durable_event_replay::{DurableEventCursor, ReplayError, ReplayLimit};
use trogonai_harness_acp::worker_handoff::{WorkerInbox, WorkerSession};
use trogonai_harness_agent::portable_journal::{Journal, JournalInputId};
use trogonai_harness_host::handoff::{ClaimRequest, RecoveryLimit, Settlement, WorkerId};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};
use trogonai_harness_output::session_event::SessionEvent;
use trogonai_harness_types::{SessionId, UnixMillis};

#[test]
fn a_recreated_inbox_replays_a_snapshot_without_running_or_consuming_queued_work() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let model = Arc::new(host::ScriptedModel::default());
        let journal_id = JournalId::new("reconnect-scope").expect("fixed identity");
        let inbox = WorkerInbox::new(store.clone(), journal_id.clone());
        inbox
            .enqueue(
                JournalInputId::new("first").expect("fixed identity"),
                "answer once",
                &[],
            )
            .await
            .expect("accepted input");
        let runtime = host::runtime(model.clone(), clock, 1).await.expect("offline runtime");
        let session_id = runtime.id().clone();
        let worker = WorkerSession::claim(
            runtime,
            store.clone(),
            ClaimRequest {
                journal_id: journal_id.clone(),
                worker: WorkerId::new("first-worker").expect("fixed identity"),
                predecessor: None,
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            },
        )
        .await
        .expect("confirmed worker");
        assert_eq!(
            worker
                .run()
                .await
                .expect("admitted turn")
                .await
                .expect("completed worker"),
            Settlement::Completed
        );
        drop(worker);
        let first = inbox
            .events_after(
                &session_id,
                None,
                ReplayLimit::new(NonZeroUsize::MIN).expect("one observation"),
            )
            .await
            .expect("first replay page");
        assert_eq!(first.events.len(), 1);
        assert!(first.has_more);
        let cursor = DurableEventCursor::from_json(&first.cursor.to_json()).expect("transportable reconnect cursor");
        let queued = JournalInputId::new("second").expect("fixed identity");
        inbox
            .enqueue(queued.clone(), "do not run on reconnect", &[])
            .await
            .expect("queued second input");
        let mut journal = Journal::open(store.clone(), journal_id.clone())
            .await
            .expect("journal reopen");
        journal.snapshot().await.expect("acknowledged snapshot");
        drop(journal);
        drop(inbox);

        let inbox = WorkerInbox::new(store.clone(), journal_id);
        let suffix = inbox
            .events_after(&session_id, Some(&cursor), ReplayLimit::default())
            .await
            .expect("recreated inbox suffix");
        assert_eq!(suffix.events.len(), 1);
        assert!(matches!(suffix.events[0].event, SessionEvent::TurnFinished { .. }));
        assert!(!suffix.has_more);
        assert_eq!(
            inbox
                .events_after(&session_id, Some(&cursor), ReplayLimit::default())
                .await,
            Ok(suffix.clone())
        );
        assert!(
            inbox
                .events_after(&session_id, Some(&suffix.cursor), ReplayLimit::default())
                .await
                .expect("end cursor")
                .events
                .is_empty()
        );
        let pending = inbox.reconnect().await.expect("pending work retained");
        assert_eq!(pending.pending_inputs().count(), 1);
        assert_eq!(pending.pending_inputs().next().expect("second input").input.id, queued);
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(model.live_streams.load(Ordering::SeqCst), 0);

        let other_session = SessionId::new("different-session").expect("fixed identity");
        assert_eq!(
            inbox
                .events_after(&other_session, Some(&cursor), ReplayLimit::default())
                .await,
            Err(ReplayError::CursorInvalid)
        );
        let other_inbox = WorkerInbox::new(store, JournalId::new("different-journal").expect("fixed identity"));
        assert_eq!(
            other_inbox
                .events_after(&session_id, Some(&cursor), ReplayLimit::default())
                .await,
            Err(ReplayError::CursorInvalid)
        );
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
    });
}

#[path = "worker_reconnect_conformance/observation_boundaries_tests.rs"]
mod observation_boundaries_tests;
