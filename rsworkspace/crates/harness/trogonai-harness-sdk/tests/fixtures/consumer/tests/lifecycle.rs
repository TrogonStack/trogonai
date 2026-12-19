use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::task::noop_waker_ref;
use futures_util::{FutureExt, StreamExt};
use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider,
};
use trogonai::{
    CommandDisposition, Error, EventEnvelope, ModelId, Prompt, ProviderFailure, RequestId, Run,
    SessionEvent, StopReason, System, TextOrigin, TurnOutcome, TurnPresentationOutcome,
};
use trogonai_harness_sdk_external_consumer_acceptance::typed_prompt;
use trogonai_native::LocalHost;

const SENTINEL: &str = "sdk-real-workspace-read-41b7";
const MAX_PUBLIC_POLLS: usize = 65_536 + 256;
const OBSERVATION_WATCHDOG: Duration = Duration::from_secs(60);
static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let path = parent.join(format!(
            "trogonai-sdk-consumer-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).expect("unique owned workspace");
        std::fs::write(path.join("proof.txt"), format!("{SENTINEL}\n")).unwrap();
        Self(path)
    }

    fn assert_unchanged(&self) {
        assert_eq!(
            std::fs::read_to_string(self.0.join("proof.txt")).unwrap(),
            format!("{SENTINEL}\n")
        );
        assert_eq!(std::fs::read_dir(&self.0).unwrap().count(), 1);
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove only this owned fixture");
    }
}

fn configured(workspace: &Workspace, provider: Arc<dyn StreamProvider>) -> System {
    System::builder()
        .host(
            LocalHost::read_only(&workspace.0)
                .unwrap()
                .profile()
                .unwrap(),
        )
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider)
        .build()
        .unwrap()
}

fn identified(id: &str, text: &str) -> Prompt {
    Prompt::identified(RequestId::new(id).unwrap(), text)
}

fn last_user(request: &ProviderRequest) -> &str {
    request
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::User { content, .. } => Some(typed_prompt(content)),
            _ => None,
        })
        .expect("actual production request contains the current user prompt")
}

fn text_events(text: &str, reason: FinishReason) -> EventStream {
    Box::pin(futures_util::stream::iter([
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            finish_reason: Some(reason),
            ..ProviderCompletion::default()
        }))),
    ]))
}

struct PollBudget {
    remaining: usize,
    started: Instant,
}

impl PollBudget {
    fn new() -> Self {
        Self {
            remaining: MAX_PUBLIC_POLLS,
            started: Instant::now(),
        }
    }

    fn check(&self) {
        assert!(
            self.started.elapsed() < OBSERVATION_WATCHDOG,
            "public observation exceeded the unchanged 60-second watchdog"
        );
    }

    fn next(&mut self, run: &mut Run<'_>) -> Poll<Option<Result<EventEnvelope, Error>>> {
        self.check();
        assert!(
            self.remaining > 0,
            "public observation exhausted its finite poll budget"
        );
        self.remaining -= 1;
        let result = run.poll_next_unpin(&mut Context::from_waker(noop_waker_ref()));
        self.check();
        result
    }
}

fn finish_terminal(run: Run<'_>, budget: &PollBudget) -> Result<TurnOutcome, Error> {
    budget.check();
    let result = run
        .finish()
        .now_or_never()
        .expect("a drained terminal run must not require unbounded further work");
    budget.check();
    result
}

fn complete(run: Run<'_>) -> (Vec<EventEnvelope>, TurnOutcome) {
    let (events, outcome) = finish(run);
    (events, outcome.expect("authoritative terminal outcome"))
}

fn finish(mut run: Run<'_>) -> (Vec<EventEnvelope>, Result<TurnOutcome, Error>) {
    let mut budget = PollBudget::new();
    let mut events = Vec::new();
    loop {
        match budget.next(&mut run) {
            Poll::Ready(Some(event)) => events.push(event.expect("complete typed observation")),
            Poll::Ready(None) => break,
            Poll::Pending => {}
        }
    }
    let outcome = finish_terminal(run, &budget);
    (events, outcome)
}

#[derive(Default)]
struct TextProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl StreamProvider for TextProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (text, reason) = match last_user(&request) {
            "first turn" => ("first-only", FinishReason::Stop),
            "second turn" => ("second-only", FinishReason::Length),
            "after drop" => ("after-drop-only", FinishReason::Stop),
            other => panic!("unexpected provider activation: {other}"),
        };
        Ok(text_events(text, reason))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[test]
fn a_live_run_refuses_another_admission_without_activating_the_provider() {
    let workspace = Workspace::new();
    let provider = Arc::new(TextProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let first_id = RequestId::new("busy-owner").unwrap();
        let run = session
            .start(Prompt::identified(first_id.clone(), "first turn"))
            .await
            .unwrap();
        let blocked = session.start(identified("busy-other", "second turn")).await;
        assert!(matches!(blocked, Err(Error::Busy)));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            session.receipt(&first_id).unwrap().disposition,
            CommandDisposition::Pending
        );
        let (_, outcome) = complete(run);
        assert_eq!(outcome.text, "first-only");
        assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    });
    workspace.assert_unchanged();
}

#[test]
fn dropping_an_unpolled_run_releases_ownership_without_starting_it_later() {
    let workspace = Workspace::new();
    let provider = Arc::new(TextProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let abandoned = RequestId::new("dropped-unpolled").unwrap();
        let run = session
            .start(Prompt::identified(abandoned.clone(), "first turn"))
            .await
            .unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        drop(run);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            session.receipt(&abandoned).unwrap().disposition,
            CommandDisposition::Unknown
        );
        let (_, outcome) = complete(
            session
                .start(identified("after-unpolled", "after drop"))
                .await
                .unwrap(),
        );
        assert_eq!(outcome.text, "after-drop-only");
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            session.receipt(&abandoned).unwrap().disposition,
            CommandDisposition::Unknown
        );
    });
    workspace.assert_unchanged();
}

#[derive(Default)]
struct Gate {
    released: AtomicBool,
    polls: AtomicUsize,
    continuations: AtomicUsize,
    dropped: AtomicUsize,
    waker: Mutex<Option<Waker>>,
}

impl Gate {
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }
}

struct DropProbe(Arc<Gate>);
impl DropProbe {
    fn gate(&self) -> &Gate {
        &self.0
    }
}
impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct GatedProvider {
    calls: AtomicUsize,
    gate: Arc<Gate>,
}

#[async_trait]
impl StreamProvider for GatedProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if last_user(&request) == "after drop" {
            return Ok(text_events("after-drop-only", FinishReason::Stop));
        }
        assert_eq!(last_user(&request), "gated turn");
        let probe = DropProbe(self.gate.clone());
        let mut stage = 0;
        Ok(Box::pin(futures_util::stream::poll_fn(move |context| {
            let gate = probe.gate();
            gate.polls.fetch_add(1, Ordering::SeqCst);
            match stage {
                0 => {
                    stage = 1;
                    Poll::Ready(Some(Ok(StreamEvent::Content(
                        "partial-before-drop".to_owned(),
                    ))))
                }
                1 if !gate.released.load(Ordering::SeqCst) => {
                    *gate.waker.lock().unwrap() = Some(context.waker().clone());
                    Poll::Pending
                }
                1 => {
                    stage = 2;
                    gate.continuations.fetch_add(1, Ordering::SeqCst);
                    Poll::Ready(Some(Ok(StreamEvent::Finished(Box::new(
                        ProviderCompletion {
                            content: Some("partial-before-drop-after-release".to_owned()),
                            finish_reason: Some(FinishReason::Stop),
                            ..ProviderCompletion::default()
                        },
                    )))))
                }
                _ => Poll::Ready(None),
            }
        })))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[test]
fn dropping_a_partially_polled_run_cannot_continue_its_provider_after_release() {
    let workspace = Workspace::new();
    let provider = Arc::new(GatedProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let abandoned = RequestId::new("dropped-partial").unwrap();
        let mut run = session
            .start(Prompt::identified(abandoned.clone(), "gated turn"))
            .await
            .unwrap();
        let mut budget = PollBudget::new();
        let mut partial = false;
        loop {
            match budget.next(&mut run) {
                Poll::Ready(Some(Ok(event))) => {
                    if matches!(event.event, SessionEvent::TextChunk { origin: TextOrigin::Assistant, ref text } if text == "partial-before-drop")
                    {
                        partial = true;
                    }
                }
                Poll::Pending if partial && provider.gate.polls.load(Ordering::SeqCst) >= 2 => {
                    break;
                }
                Poll::Pending => {}
                other => panic!("gated turn must remain incomplete until release: {other:?}"),
            }
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        drop(run);
        assert_eq!(provider.gate.dropped.load(Ordering::SeqCst), 1);
        assert_eq!(
            session.receipt(&abandoned).unwrap().disposition,
            CommandDisposition::Unknown
        );
        let old_polls = provider.gate.polls.load(Ordering::SeqCst);
        provider.gate.release();
        let (_, outcome) = complete(
            session
                .start(identified("after-partial", "after drop"))
                .await
                .unwrap(),
        );
        assert_eq!(outcome.text, "after-drop-only");
        assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        assert_eq!(provider.gate.polls.load(Ordering::SeqCst), old_polls);
        assert_eq!(provider.gate.continuations.load(Ordering::SeqCst), 0);
        assert_eq!(
            session.receipt(&abandoned).unwrap().disposition,
            CommandDisposition::Unknown
        );
    });
    workspace.assert_unchanged();
}

#[test]
fn two_turns_keep_their_own_text_stop_reason_identity_and_cursor() {
    let workspace = Workspace::new();
    let provider = Arc::new(TextProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let first_id = RequestId::new("distinct-first").unwrap();
        let second_id = RequestId::new("distinct-second").unwrap();
        let (first_events, first) = complete(
            session
                .start(Prompt::identified(first_id.clone(), "first turn"))
                .await
                .unwrap(),
        );
        let (second_events, second) = complete(
            session
                .start(Prompt::identified(second_id.clone(), "second turn"))
                .await
                .unwrap(),
        );
        assert_eq!(first.text, "first-only");
        assert_eq!(first.stop_reason, StopReason::EndTurn);
        assert_eq!(second.text, "second-only");
        assert_eq!(second.stop_reason, StopReason::MaxOutputTokens);
        assert_eq!(first.receipt.request_id, first_id);
        assert_eq!(second.receipt.request_id, second_id);
        assert_eq!(first.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(second.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(first.after_sequence, first_events.last().unwrap().seq);
        assert_eq!(second.after_sequence, second_events.last().unwrap().seq);
        assert_ne!(first_events[0].turn_id, second_events[0].turn_id);
        assert_eq!(second_events[0].seq.get(), first.after_sequence.get() + 1);
        for (index, event) in second_events.iter().enumerate() {
            assert_eq!(event.session_id, *session.id());
            assert_eq!(event.turn_id, second_events[0].turn_id);
            assert_eq!(
                event.seq.get(),
                first.after_sequence.get() + index as u64 + 1
            );
        }
        assert_eq!(session.receipt(&first_id).unwrap(), first.receipt);
        assert_eq!(session.receipt(&second_id).unwrap(), second.receipt);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    });
    workspace.assert_unchanged();
}

#[derive(Default)]
struct RefusingProvider {
    calls: AtomicUsize,
}

#[async_trait]
impl StreamProvider for RefusingProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(last_user(&request), "deterministic refusal");
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ProviderError::BadRequest(
            "controlled request refusal".to_owned(),
        ))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[test]
fn a_provider_refusal_is_a_failed_model_turn_without_fabricated_assistant_text() {
    let workspace = Workspace::new();
    let provider = Arc::new(RefusingProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let (events, outcome) = finish(
            session
                .start(identified("provider-refusal", "deterministic refusal"))
                .await
                .unwrap(),
        );
        assert!(
            matches!(outcome, Err(Error::Provider(ProviderFailure::HttpError))),
            "{outcome:?}"
        );
        let id = RequestId::new("provider-refusal").unwrap();
        assert_eq!(
            session.receipt(&id).unwrap().disposition,
            CommandDisposition::Rejected
        );
        let retry = session
            .start(identified("provider-refusal", "deterministic refusal"))
            .await;
        assert!(
            matches!(retry, Err(Error::Provider(ProviderFailure::HttpError))),
            "an identical retry keeps the failure"
        );
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            1,
            "BadRequest is not a retryable call"
        );
        assert!(!events.iter().any(|event| matches!(&event.event,
            SessionEvent::TextChunk { origin: TextOrigin::Assistant, text } if !text.is_empty())));
        assert!(matches!(
            &events.last().unwrap().event,
            SessionEvent::TurnFinished {
                outcome: TurnPresentationOutcome::Failed
            }
        ));
        // The session outlives the failure: a new identity reaches the provider.
        let (_, next) = finish(
            session
                .start(identified("provider-refusal-2", "deterministic refusal"))
                .await
                .unwrap(),
        );
        assert!(
            matches!(next, Err(Error::Provider(ProviderFailure::HttpError))),
            "{next:?}"
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    });
    workspace.assert_unchanged();
}

const OVERFLOW_CHUNK_BYTES: usize = 8 * 1024;
const OVERFLOW_CHUNKS: usize = 4096;

#[derive(Default)]
struct OverflowProvider {
    calls: AtomicUsize,
    emitted: Arc<AtomicUsize>,
    polls: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

struct OverflowDrop(Arc<AtomicUsize>);
impl Drop for OverflowDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl StreamProvider for OverflowProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(last_user(&request), "overflow observations");
        assert_eq!(
            self.calls.fetch_add(1, Ordering::SeqCst),
            0,
            "overflow cannot restart provider work"
        );
        let emitted = self.emitted.clone();
        let polls = self.polls.clone();
        let drop_probe = OverflowDrop(self.dropped.clone());
        let mut finished = false;
        Ok(Box::pin(futures_util::stream::poll_fn(move |_| {
            let _held = &drop_probe;
            polls.fetch_add(1, Ordering::SeqCst);
            if emitted.load(Ordering::SeqCst) < OVERFLOW_CHUNKS {
                emitted.fetch_add(1, Ordering::SeqCst);
                return Poll::Ready(Some(Ok(StreamEvent::Content(
                    "x".repeat(OVERFLOW_CHUNK_BYTES),
                ))));
            }
            if !finished {
                finished = true;
                return Poll::Ready(Some(Ok(StreamEvent::Finished(Box::new(
                    ProviderCompletion {
                        finish_reason: Some(FinishReason::Stop),
                        ..ProviderCompletion::default()
                    },
                )))));
            }
            Poll::Ready(None)
        })))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

#[test]
fn real_observation_retention_overflow_ends_with_its_typed_error_and_no_later_work() {
    let workspace = Workspace::new();
    let provider = Arc::new(OverflowProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let mut run = session
            .start(identified("observation-overflow", "overflow observations"))
            .await
            .unwrap();
        let mut budget = PollBudget::new();
        loop {
            match budget.next(&mut run) {
                Poll::Ready(Some(Ok(_))) | Poll::Pending => {}
                Poll::Ready(Some(Err(Error::ObservationLimit))) => break,
                other => {
                    panic!("original retention limit must surface ObservationLimit: {other:?}")
                }
            }
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert!(
            provider.emitted.load(Ordering::SeqCst) < OVERFLOW_CHUNKS,
            "overflow must stop the finite 32-MiB source before consuming it all"
        );
        assert_eq!(provider.dropped.load(Ordering::SeqCst), 1);
        let polls = provider.polls.load(Ordering::SeqCst);
        for _ in 0..2 {
            assert!(matches!(budget.next(&mut run), Poll::Ready(None)));
        }
        assert!(
            matches!(finish_terminal(run, &budget), Err(Error::ObservationLimit)),
            "finish must preserve the terminal retention error after the stream reported it"
        );
        assert_eq!(provider.polls.load(Ordering::SeqCst), polls);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    });
    workspace.assert_unchanged();
}

#[test]
fn finishing_a_cached_replay_cannot_release_another_runs_execution_ownership() {
    let workspace = Workspace::new();
    let provider = Arc::new(TextProvider::default());
    let system = configured(&workspace, provider.clone());
    block_on(async {
        let session = system.open().await.unwrap();
        let first_id = RequestId::new("replay-owner-first").unwrap();
        let first_prompt = Prompt::identified(first_id.clone(), "first turn");
        let (first_events, first) = complete(session.start(first_prompt.clone()).await.unwrap());
        assert_eq!(first.text, "first-only");
        assert_eq!(first.stop_reason, StopReason::EndTurn);
        assert_eq!(first.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

        let replay = session.start(first_prompt).await.unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        let second_id = RequestId::new("replay-owner-second").unwrap();
        let second = session
            .start(Prompt::identified(second_id.clone(), "second turn"))
            .await
            .expect("a cached replay does not own execution or block a distinct turn");
        assert_eq!(
            session.receipt(&second_id).unwrap().disposition,
            CommandDisposition::Pending
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

        let replayed = replay.finish().await.unwrap();
        assert_eq!(replayed.receipt, first.receipt);
        assert_eq!(replayed.after_sequence, first.after_sequence);
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        let third_id = RequestId::new("replay-owner-third").unwrap();
        assert_eq!(
            session.receipt(&third_id).unwrap().disposition,
            CommandDisposition::Unknown
        );
        let third = session
            .start(Prompt::identified(third_id.clone(), "after drop"))
            .await;
        let third_receipt = session.receipt(&third_id).unwrap();
        let error = match third {
            Err(error) => error,
            Ok(_) => panic!("finishing replay admitted a third run; receipt={third_receipt:?}"),
        };
        assert!(
            matches!(&error, Error::Busy),
            "finishing replay must preserve the second run's ownership; got {error:?}; third receipt={third_receipt:?}"
        );
        assert_eq!(
            third_receipt.disposition,
            CommandDisposition::Unknown,
            "Busy must not consume a production request receipt"
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

        let (second_events, outcome) = complete(second);
        assert_eq!(outcome.receipt.request_id, second_id);
        assert_eq!(outcome.receipt.disposition, CommandDisposition::Accepted);
        assert_eq!(outcome.text, "second-only");
        assert_eq!(outcome.stop_reason, StopReason::MaxOutputTokens);
        assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
        assert_eq!(outcome.after_sequence, second_events.last().unwrap().seq);
        assert_eq!(second_events[0].seq.get(), first.after_sequence.get() + 1);
        assert_ne!(second_events[0].turn_id, first_events[0].turn_id);
        for (index, event) in second_events.iter().enumerate() {
            assert_eq!(event.session_id, *session.id());
            assert_eq!(event.turn_id, second_events[0].turn_id);
            assert_eq!(
                event.seq.get(),
                first.after_sequence.get() + index as u64 + 1
            );
        }
        assert_eq!(session.receipt(&second_id).unwrap(), outcome.receipt);
        assert_eq!(session.receipt(&first_id).unwrap(), first.receipt);
        assert_eq!(
            session.receipt(&third_id).unwrap().disposition,
            CommandDisposition::Unknown
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    });
    workspace.assert_unchanged();
}
