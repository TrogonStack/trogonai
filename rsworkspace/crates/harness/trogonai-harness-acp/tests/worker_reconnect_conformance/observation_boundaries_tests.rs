use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use trogonai_harness_acp::embedding::{Disposition, TurnTask};
use trogonai_harness_acp::prompt::permission_option::PermissionOption;
use trogonai_harness_agent::portable_journal::JournalEvent;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_output::session_event::{
    EventEnvelope, EventJournal, EventSequence, JournalError as ObservationError, SessionObserver,
};
use trogonai_harness_types::history::{CompactedSummaryHistoryTurn, HistoryTurn};
use trogonai_harness_types::{
    ContentHash, FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName, ToolOutcomeKind, TurnId,
    TurnPresentationOutcome,
};

struct Reply {
    before: Vec<StreamEvent>,
    gate: CancelToken,
    after: Vec<StreamEvent>,
}

struct Model {
    replies: Mutex<VecDeque<Reply>>,
    requests: AtomicUsize,
    live: Arc<AtomicUsize>,
}

impl Model {
    fn new(replies: Vec<Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            requests: AtomicUsize::new(0),
            live: Arc::new(AtomicUsize::new(0)),
        })
    }
}

struct CountedStream {
    stream: EventStream,
    live: Arc<AtomicUsize>,
}

impl Stream for CountedStream {
    type Item = Result<StreamEvent, ProviderError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.stream.as_mut().poll_next(cx)
    }
}

impl Drop for CountedStream {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl StreamProvider for Model {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("offline/model").expect("fixture model")])
    }
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let Reply { before, gate, after } = self
            .replies
            .lock()
            .expect("fixture model lock")
            .pop_front()
            .expect("only scripted model requests are authorized");
        self.live.fetch_add(1, Ordering::SeqCst);
        let tail = futures_util::stream::once(async move {
            gate.cancelled().await;
            futures_util::stream::iter(after.into_iter().map(Ok))
        })
        .flatten();
        let stream = Box::pin(futures_util::stream::iter(before.into_iter().map(Ok)).chain(tail));
        Ok(Box::pin(CountedStream {
            stream,
            live: self.live.clone(),
        }))
    }
}

struct Effect {
    spec: ToolSpec,
    calls: AtomicUsize,
}

impl Effect {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("record_value").expect("fixture tool"),
                description: "Record only an explicitly approved value".into(),
                input_schema: serde_json::json!({"type":"object"}),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait(?Send)]
impl Tool for Effect {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn requires_approval(&self) -> bool {
        true
    }
    async fn call(&self, arguments: serde_json::Value, _: &ToolContext) -> Result<ToolOutcome, ToolError> {
        assert_eq!(arguments, serde_json::json!({"value":"synthetic-source-marker"}));
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::text("recorded synthetic-source-marker"))
    }
}

struct Capture {
    session: SessionId,
    journal: RefCell<EventJournal>,
    boundaries: RefCell<Vec<(String, String)>>,
}

impl Capture {
    fn new(session: SessionId) -> Rc<Self> {
        Rc::new(Self {
            journal: RefCell::new(EventJournal::new(session.clone())),
            session,
            boundaries: RefCell::new(Vec::new()),
        })
    }
    fn events(&self) -> Vec<EventEnvelope> {
        self.journal
            .borrow()
            .events_after(None)
            .expect("ordered retained observations")
            .to_vec()
    }
    fn reconnect(&self, after: Option<EventSequence>) -> Vec<EventEnvelope> {
        let encoded = self.journal.borrow().to_jsonl().expect("source observation export");
        EventJournal::from_jsonl(self.session.clone(), &encoded)
            .expect("consumer reconnect import")
            .events_after(after)
            .expect("acknowledged cursor")
            .to_vec()
    }
    fn assert_every_boundary(&self) {
        let complete = self.events();
        assert!(!complete.is_empty());
        assert_eq!(
            complete.iter().map(|event| event.seq.get()).collect::<Vec<_>>(),
            (1..=complete.len() as u64).collect::<Vec<_>>()
        );
        for (before, after) in self.boundaries.borrow().iter() {
            for snapshot in [before, after] {
                let imported = EventJournal::from_jsonl(self.session.clone(), snapshot)
                    .expect("snapshot at a real observation callback");
                let mut delivered = imported.events_after(None).expect("retained snapshot").to_vec();
                let cursor = delivered.last().map(|event| event.seq);
                delivered.extend(self.reconnect(cursor));
                assert_eq!(
                    delivered, complete,
                    "snapshot and suffix cover each publication exactly once"
                );
            }
        }
        let encoded = self.journal.borrow().to_jsonl().expect("export");
        assert!(matches!(
            EventJournal::from_jsonl(
                SessionId::new("wrong-observer-session").expect("fixture session"),
                &encoded
            ),
            Err(ObservationError::InvalidEnvelope)
        ));
        let truncated = encoded.lines().skip(1).collect::<Vec<_>>().join("\n");
        assert!(
            matches!(
                EventJournal::from_jsonl(self.session.clone(), &truncated),
                Err(ObservationError::InvalidEnvelope)
            ),
            "lost retained prefix cannot be imported as contiguous replay"
        );
        assert_eq!(
            self.journal
                .borrow()
                .events_after(Some(EventSequence::new(complete.len() as u64 + 1))),
            Err(ObservationError::FutureCursor)
        );
    }
}

impl SessionObserver for Capture {
    fn observe(&self, session: &SessionId, turn: TurnId, event: SessionEvent) {
        assert_eq!(session, &self.session);
        let mut journal = self.journal.borrow_mut();
        let before = journal.to_jsonl().expect("snapshot before publication");
        journal.append(turn, event).expect("retained source observation");
        let after = journal.to_jsonl().expect("snapshot after publication");
        self.boundaries.borrow_mut().push((before, after));
    }
}

fn poll(task: &mut TurnTask) -> Poll<()> {
    task.as_mut()
        .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
}
fn complete(content: Option<&str>, calls: Vec<ToolCall>) -> StreamEvent {
    StreamEvent::Finished(Box::new(ProviderCompletion {
        finish_reason: Some(if calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        }),
        content: content.map(str::to_owned),
        tool_calls: calls,
        ..ProviderCompletion::default()
    }))
}

#[test]
fn native_reconnect_preserves_reasoning_permission_and_tool_identity_without_executing_work() {
    block_on(async {
        let gate = CancelToken::new();
        let call = ToolCall::local(
            ToolCallId::new("record-once").expect("fixture call"),
            ToolName::new("record_value").expect("fixture tool"),
            r#"{"value":"synthetic-source-marker"}"#.into(),
        );
        let open = CancelToken::new();
        open.cancel();
        let model = Model::new(vec![
            Reply {
                before: vec![StreamEvent::Reasoning("original synthetic reasoning".into())],
                gate: gate.clone(),
                after: vec![complete(None, vec![call.clone()])],
            },
            Reply {
                before: Vec::new(),
                gate: open,
                after: vec![
                    StreamEvent::Content("final source answer".into()),
                    complete(Some("final source answer"), Vec::new()),
                ],
            },
        ]);
        let effect = Effect::new();
        let tools = trogonai_harness_tooling::Registry::new()
            .with(effect.clone())
            .expect("real tool registry");
        let runtime = host::observing_runtime(model.clone(), Arc::new(FixedClock::new()), 20, tools)
            .await
            .expect("real portable native runtime");
        let store = Arc::new(MemoryJournalStore::default());
        let journal_id = JournalId::new("native-observation-boundaries").expect("fixture journal");
        runtime
            .attach_journal(store.clone(), journal_id.clone())
            .await
            .expect("host-owned durable journal");
        let capture = Capture::new(runtime.id().clone());
        runtime.observe(capture.clone()).await;
        let (_, task) = runtime.prompt("first", "record once after approval", &[]).await;
        let mut task = task.expect("admitted real prompt");
        assert!(poll(&mut task).is_pending());
        let reasoning = capture.events().into_iter().find(|event| matches!(&event.event, SessionEvent::ReasoningChunk { text } if text == "original synthetic reasoning")).expect("source reasoning before the gate");
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
        assert!(
            capture
                .reconnect(Some(reasoning.seq))
                .iter()
                .all(|event| !matches!(event.event, SessionEvent::ReasoningChunk { .. }))
        );
        let reasoning_tail = capture.events().last().expect("current native observation tail").seq;
        assert!(capture.reconnect(Some(reasoning_tail)).is_empty());
        gate.cancel();
        assert!(
            poll(&mut task).is_pending(),
            "permission boundary observations: {:?}",
            capture.events()
        );
        let permission = capture
            .events()
            .into_iter()
            .find_map(|event| match event.event {
                SessionEvent::PermissionRequested {
                    request_id,
                    call_id,
                    arguments_json,
                    ..
                } => {
                    assert_eq!(call_id, call.id);
                    assert_eq!(arguments_json, call.arguments_json);
                    Some((event.seq, request_id))
                }
                _ => None,
            })
            .expect("actual pending permission identity");
        let replay = capture.reconnect(Some(reasoning.seq));
        assert!(replay.iter().any(|event| matches!(event.event, SessionEvent::PermissionRequested { request_id, .. } if request_id == permission.1)));
        assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        let inbox = WorkerInbox::new(store.clone(), journal_id.clone());
        assert!(
            inbox
                .events_after(runtime.id(), None, ReplayLimit::default())
                .await
                .expect("committed history remains separate from transient reasoning and permission")
                .events
                .is_empty()
        );
        assert_eq!(
            runtime
                .respond_permission("approve", permission.1, PermissionOption::AllowOnce)
                .disposition,
            Disposition::Accepted
        );
        assert_eq!(
            runtime
                .respond_permission("duplicate-approval", permission.1, PermissionOption::AllowOnce)
                .disposition,
            Disposition::Rejected
        );
        task.await;
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        assert_eq!(model.requests.load(Ordering::SeqCst), 2);
        assert_eq!(model.live.load(Ordering::SeqCst), 0);
        let events = capture.events();
        assert_eq!(events.iter().filter(|event| matches!(&event.event, SessionEvent::ToolFinished { call_id, outcome: ToolOutcomeKind::Completed, result: Some(result) } if call_id == &call.id && result == "recorded synthetic-source-marker")).count(), 1);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event.event,
                    SessionEvent::TurnFinished {
                        outcome: TurnPresentationOutcome::Completed
                    }
                ))
                .count(),
            1
        );
        capture.assert_every_boundary();
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        assert_eq!(model.requests.load(Ordering::SeqCst), 2);
        let session_id = runtime.id().clone();
        drop(runtime);
        inbox
            .enqueue(
                JournalInputId::new("queued-after-completion").expect("fixture input"),
                "replay must not activate this",
                &[],
            )
            .await
            .expect("accepted queued work");
        let page = inbox
            .events_after(
                &session_id,
                None,
                ReplayLimit::new(NonZeroUsize::MIN).expect("one event"),
            )
            .await
            .expect("committed tool history page");
        let mut future = page.cursor.to_json();
        future["sequence"] = serde_json::json!(u64::MAX);
        let future = DurableEventCursor::from_json(&future).expect("structurally valid future cursor");
        assert_eq!(
            inbox
                .events_after(&session_id, Some(&future), ReplayLimit::default())
                .await,
            Err(ReplayError::CursorInvalid)
        );
        let mut stale = page.cursor.to_json();
        stale["prefix"] = serde_json::to_value(ContentHash::of(b"unacknowledged-prefix")).expect("fixture digest");
        let stale = DurableEventCursor::from_json(&stale).expect("structurally valid changed prefix");
        assert_eq!(
            inbox
                .events_after(&session_id, Some(&stale), ReplayLimit::default())
                .await,
            Err(ReplayError::CursorInvalid)
        );
        let mut journal = Journal::open(store.clone(), journal_id.clone())
            .await
            .expect("host-authorized history rewrite");
        let removed = journal.state().history().len();
        assert_eq!(removed, 1);
        let mut summary = CompactedSummaryHistoryTurn::new("host-committed compacted source", removed, 1);
        summary.legacy.root_user_messages_complete = false;
        summary.legacy.permission_feedback_complete = false;
        journal
            .append(JournalEvent::HistoryReplaced(vec![HistoryTurn::CompactedSummary(
                summary,
            )]))
            .await
            .expect("acknowledged compaction source replacement");
        journal.snapshot().await.expect("compacted snapshot");
        drop(journal);
        let recreated = WorkerInbox::new(store, journal_id);
        assert_eq!(
            recreated
                .events_after(&session_id, Some(&page.cursor), ReplayLimit::default())
                .await,
            Err(ReplayError::CursorInvalid)
        );
        let compacted = recreated
            .events_after(&session_id, None, ReplayLimit::default())
            .await
            .expect("fresh compacted observation projection");
        assert_eq!(compacted.events.len(), 1);
        assert_eq!(
            compacted.events[0].event,
            SessionEvent::Compaction {
                summary: "host-committed compacted source".into(),
                removed_turn_count: 1,
                compaction_count: 1
            }
        );
        assert_eq!(
            recreated
                .reconnect()
                .await
                .expect("queued work retained across replay and compaction")
                .pending_inputs()
                .count(),
            1
        );
        assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
        assert_eq!(model.requests.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn native_reconnect_after_cancellation_is_terminal_without_reopening_the_provider() {
    block_on(async {
        let model = Model::new(vec![Reply {
            before: vec![
                StreamEvent::Reasoning("cancelled source reasoning".into()),
                StreamEvent::Content("partial source answer".into()),
            ],
            gate: CancelToken::new(),
            after: Vec::new(),
        }]);
        let runtime = host::observing_runtime(
            model.clone(),
            Arc::new(FixedClock::new()),
            21,
            trogonai_harness_tooling::Registry::new(),
        )
        .await
        .expect("real cancellation runtime");
        let store = Arc::new(MemoryJournalStore::default());
        let journal_id = JournalId::new("native-cancel-reconnect").expect("fixture journal");
        runtime
            .attach_journal(store.clone(), journal_id.clone())
            .await
            .expect("durable cancellation journal");
        let capture = Capture::new(runtime.id().clone());
        runtime.observe(capture.clone()).await;
        let (_, task) = runtime.prompt("held", "cancel this live source", &[]).await;
        let mut task = task.expect("actual active prompt");
        assert!(poll(&mut task).is_pending());
        let cursor = capture.events().last().expect("published partial source").seq;
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(model.live.load(Ordering::SeqCst), 1);
        assert!(capture.reconnect(Some(cursor)).is_empty());
        assert_eq!(runtime.cancel("stop").await.disposition, Disposition::Accepted);
        task.await;
        let suffix = capture.reconnect(Some(cursor));
        assert_eq!(
            suffix
                .iter()
                .filter(|event| matches!(
                    event.event,
                    SessionEvent::TurnFinished {
                        outcome: TurnPresentationOutcome::Interrupted
                    }
                ))
                .count(),
            1
        );
        capture.assert_every_boundary();
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(model.live.load(Ordering::SeqCst), 0);
        let inbox = WorkerInbox::new(store, journal_id);
        let replay = inbox
            .events_after(runtime.id(), None, ReplayLimit::default())
            .await
            .expect("committed cancellation source");
        assert_eq!(
            replay
                .events
                .iter()
                .filter(|event| matches!(
                    event.event,
                    SessionEvent::TurnFinished {
                        outcome: TurnPresentationOutcome::Interrupted
                    }
                ))
                .count(),
            1
        );
        assert_eq!(
            inbox
                .reconnect()
                .await
                .expect("cancelled prompt accounted for")
                .pending_inputs()
                .count(),
            0
        );
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
    });
}
