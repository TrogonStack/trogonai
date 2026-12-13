//! Guest-driven failure modes: a turn settles exactly once whatever goes wrong
//! around it.
//!
//! Failed persistence, a consumer that never reads, and an oversized command
//! each have one right answer here: no stuck turn, no duplicate completion,
//! and an honest disposition.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ProviderUsage};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::{
    SessionError as StoreError, SessionMetadata,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::VersionedBytes;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, SessionError, SessionEvent, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, InMemorySessionBackend, SessionBackend, StorageFuture, StoreScope,
    UnavailableSessionBackend, embed, embed_linker, engine, store,
};
use wasmtime::component::{Component, ResourceAny, Source, StreamConsumer, StreamResult};
use wasmtime::{Store, StoreContextMut};

const OPEN: &[u8] = br#"{"defaultModel":"rust/test1"}"#;

fn completion(text: &str) -> ProviderCompletion {
    ProviderCompletion {
        content: Some(text.to_owned()),
        finish_reason: Some(FinishReason::Stop),
        usage: ProviderUsage {
            input_tokens: Some(4),
            output_tokens: Some(5),
            ..ProviderUsage::default()
        },
        ..ProviderCompletion::default()
    }
}

fn finished(text: &str) -> EventStream {
    let text = text.to_owned();
    Box::pin(stream::iter([
        Ok(StreamEvent::Content(text.clone())),
        Ok(StreamEvent::Finished(Box::new(completion(&text)))),
    ]))
}

/// A provider that answers every turn with one delta and a clean finish,
/// counting the turns it was asked for.
struct Provider(Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(finished("settled"))
    }
}

/// A provider whose first stream fails after one delta. The guest asks once
/// more; that continuation finishes cleanly.
struct Interrupted(Arc<AtomicUsize>);

#[async_trait]
impl HostProviderBackend for Interrupted {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let attempt = self.0.fetch_add(1, Ordering::SeqCst);
        if attempt == 0 {
            return Ok(Box::pin(stream::iter([
                Ok(StreamEvent::Content("partial".to_owned())),
                Err(ProviderError::Upstream {
                    status: 502,
                    message: "connection terminated".to_owned(),
                }),
            ])));
        }
        Ok(finished("settled"))
    }
}

#[derive(Clone, Copy)]
enum CommitPhase {
    Reservation,
    ReplyUsage,
    History,
}

impl CommitPhase {
    fn matches(self, value: &[u8]) -> bool {
        let encoded = std::str::from_utf8(value).expect("canonical session bytes");
        let state = trogonai_harness_session::durable_state_codec::decode_state(
            &trogonai_harness_wasmtime_host::durable_state_text(encoded),
            Default::default(),
        )
        .expect("canonical session state");
        match self {
            Self::Reservation => state
                .recovery_checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.attempts.outstanding_reservation()),
            Self::ReplyUsage => !state.reply_usage.is_empty(),
            Self::History => !state.history.is_empty(),
        }
    }
}

struct FailsAtPhase {
    inner: InMemorySessionBackend,
    commits: AtomicUsize,
    failed: AtomicUsize,
    phase: CommitPhase,
}

impl FailsAtPhase {
    fn new(phase: CommitPhase) -> Self {
        Self {
            inner: InMemorySessionBackend::new(),
            commits: AtomicUsize::new(0),
            failed: AtomicUsize::new(0),
            phase,
        }
    }
}

impl SessionBackend for FailsAtPhase {
    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<VersionedBytes>, StoreError>> {
        self.inner.session_load(scope, id)
    }

    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, StoreError>> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        if self.failed.load(Ordering::SeqCst) == 0 && !self.phase.matches(&value) {
            return self.inner.session_commit(scope, id, value, expected_revision);
        }
        self.failed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(StoreError::Failed) })
    }

    fn session_list(&self, scope: &StoreScope) -> StorageFuture<'_, Result<Vec<SessionMetadata>, StoreError>> {
        self.inner.session_list(scope)
    }

    fn session_remove(&self, scope: &StoreScope, id: String) -> StorageFuture<'_, Result<(), StoreError>> {
        self.inner.session_remove(scope, id)
    }
}

struct Forward(tokio::sync::mpsc::UnboundedSender<SessionEvent>);

impl StreamConsumer<HostState> for Forward {
    type Item = SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

/// A consumer that is never ready: the slowest reader there is.
struct NeverReads(Arc<AtomicUsize>);

impl StreamConsumer<HostState> for NeverReads {
    type Item = SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _store: StoreContextMut<HostState>,
        _source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Poll::Pending
    }
}

type Opened = (Store<HostState>, embed::Embed, Result<ResourceAny, SessionError>);

async fn open_session(state: HostState) -> anyhow::Result<Option<Opened>> {
    let Some(path) = support::required_component("trogonai-embed.wasm") else {
        return Ok(None);
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let mut store = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| agent.call_open(accessor, Some(OPEN.to_vec())).await)
        .await??;
    Ok(Some((store, instance, session)))
}

async fn prompt(
    store: &mut Store<HostState>,
    instance: &embed::Embed,
    session: ResourceAny,
    request_id: &str,
) -> anyhow::Result<Disposition> {
    let agent = instance.trogonstack_trogonai_agent();
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, request_id.to_owned(), "hello".to_owned(), Vec::new())
                .await
        })
        .await??;
    Ok(receipt.disposition)
}

/// Polls `command-status` until the turn is no longer pending.
async fn settled(
    store: &mut Store<HostState>,
    instance: &embed::Embed,
    session: ResourceAny,
    request_id: &str,
) -> anyhow::Result<(Disposition, Option<String>)> {
    let agent = instance.trogonstack_trogonai_agent();
    tokio::time::timeout(
        Duration::from_secs(20),
        store.run_concurrent(async |accessor| {
            loop {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, request_id.to_owned())
                    .await?;
                if status.disposition != Disposition::Pending {
                    return Ok::<_, anyhow::Error>((status.disposition, status.message));
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await??
}

/// Every event retained for the session, from the start, until the last
/// turn ends.
async fn replay(
    store: &mut Store<HostState>,
    instance: &embed::Embed,
    session: ResourceAny,
) -> anyhow::Result<Result<Vec<SessionEvent>, SessionError>> {
    let agent = instance.trogonstack_trogonai_agent();
    let stream = match store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await??
    {
        Ok(stream) => stream,
        Err(error) => return Ok(Err(error)),
    };
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    stream.pipe(&mut *store, Forward(send))?;
    let events = tokio::time::timeout(
        Duration::from_secs(20),
        store.run_concurrent(async |_| {
            let mut all = Vec::new();
            while let Some(event) = receive.recv().await {
                let finished = matches!(event.event, Observation::TurnFinished(_));
                all.push(event);
                if finished {
                    break;
                }
            }
            all
        }),
    )
    .await??;
    Ok(Ok(events))
}

fn finished_outcomes(events: &[SessionEvent]) -> Vec<TurnOutcome> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Observation::TurnFinished(outcome) => Some(*outcome),
            _ => None,
        })
        .collect()
}

fn contiguous(events: &[SessionEvent]) -> bool {
    events
        .iter()
        .enumerate()
        .all(|(index, event)| event.seq == index as u64 + 1)
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_session_store_that_is_down_at_open_refuses_cleanly() -> anyhow::Result<()> {
    let stores = HostStores::in_memory().with_sessions(Arc::new(UnavailableSessionBackend));
    let state = HostState::with_in_memory_stores(stores)
        .with_provider_service(support::host_provider_service(Arc::new(Provider(Arc::default()))));
    let Some((_store, _instance, session)) = open_session(state).await? else {
        return Ok(());
    };
    assert!(matches!(session, Err(SessionError::Failed(_))), "{session:?}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_turn_whose_persistence_fails_still_settles_exactly_once() -> anyhow::Result<()> {
    for (phase, expected_message) in [
        (CommitPhase::ReplyUsage, "completed reply usage could not be persisted"),
        (CommitPhase::History, "the session store did not answer"),
    ] {
        persistence_failure_settles_once(phase, Some(expected_message), 1).await?;
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_refused_durable_reservation_prevents_provider_delivery() -> anyhow::Result<()> {
    persistence_failure_settles_once(CommitPhase::Reservation, None, 0).await
}

async fn persistence_failure_settles_once(
    phase: CommitPhase,
    expected_message: Option<&str>,
    expected_provider_calls: usize,
) -> anyhow::Result<()> {
    let turns = Arc::new(AtomicUsize::new(0));
    let sessions = Arc::new(FailsAtPhase::new(phase));
    let stores = HostStores::in_memory().with_sessions(Arc::clone(&sessions) as Arc<dyn SessionBackend>);
    let state = HostState::with_in_memory_stores(stores)
        .with_provider_service(support::host_provider_service(Arc::new(Provider(Arc::clone(&turns)))));
    let Some((mut store, instance, session)) = open_session(state).await? else {
        return Ok(());
    };
    let session = session.map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    assert_eq!(sessions.commits.load(Ordering::SeqCst), 1, "open persisted the session");

    assert_eq!(
        prompt(&mut store, &instance, session, "turn").await?,
        Disposition::Pending
    );
    let (disposition, message) = settled(&mut store, &instance, session, "turn").await?;
    assert_eq!(turns.load(Ordering::SeqCst), expected_provider_calls);
    assert!(
        sessions.failed.load(Ordering::SeqCst) > 0,
        "the turn tried to persist and was refused"
    );

    let events = replay(&mut store, &instance, session)
        .await?
        .map_err(|error| anyhow::anyhow!("replay: {error:?}"))?;
    assert!(contiguous(&events), "{events:?}");
    assert_eq!(finished_outcomes(&events), vec![TurnOutcome::Failed], "{events:?}");
    assert_eq!(disposition, Disposition::Rejected);
    if let Some(expected_message) = expected_message {
        assert_eq!(
            message.as_deref(),
            Some(expected_message),
            "the failure names the store, not the model"
        );
    } else {
        assert!(message.as_deref().is_some_and(|message| !message.is_empty()));
    }

    // The store never came back, and the next turn is not held hostage by it.
    assert_eq!(
        prompt(&mut store, &instance, session, "s-turn").await?,
        Disposition::Pending
    );
    let (disposition, _) = settled(&mut store, &instance, session, "s-turn").await?;
    assert_ne!(disposition, Disposition::Pending);
    assert_eq!(
        turns.load(Ordering::SeqCst),
        expected_provider_calls,
        "the refused next reservation must prevent another provider request"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_consumer_that_never_reads_does_not_hold_the_turn_or_the_journal() -> anyhow::Result<()> {
    let turns = Arc::new(AtomicUsize::new(0));
    let state = HostState::in_memory()
        .with_provider_service(support::host_provider_service(Arc::new(Provider(Arc::clone(&turns)))));
    let Some((mut store, instance, session)) = open_session(state).await? else {
        return Ok(());
    };
    let session = session.map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let agent = instance.trogonstack_trogonai_agent();

    assert_eq!(
        prompt(&mut store, &instance, session, "turn").await?,
        Disposition::Pending
    );
    // Follow the live turn, and never read what arrives.
    let stalled = store
        .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
        .await??
        .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
    let polls = Arc::new(AtomicUsize::new(0));
    stalled.pipe(&mut store, NeverReads(Arc::clone(&polls)))?;

    let (disposition, message) = settled(&mut store, &instance, session, "turn").await?;
    assert_eq!(disposition, Disposition::Accepted, "{message:?}");
    assert_eq!(turns.load(Ordering::SeqCst), 1);
    assert!(
        polls.load(Ordering::SeqCst) > 0,
        "the stalled reader was offered events"
    );

    // A second reader sees the whole turn, contiguous and finished once.
    let events = replay(&mut store, &instance, session)
        .await?
        .map_err(|error| anyhow::anyhow!("replay: {error:?}"))?;
    assert!(contiguous(&events), "{events:?}");
    assert_eq!(finished_outcomes(&events), vec![TurnOutcome::Completed], "{events:?}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn an_oversized_request_id_or_prompt_is_rejected_without_a_turn() -> anyhow::Result<()> {
    let turns = Arc::new(AtomicUsize::new(0));
    let state = HostState::in_memory()
        .with_provider_service(support::host_provider_service(Arc::new(Provider(Arc::clone(&turns)))));
    let Some((mut store, instance, session)) = open_session(state).await? else {
        return Ok(());
    };
    let session = session.map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let agent = instance.trogonstack_trogonai_agent();

    let oversized = "x".repeat(257);
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, oversized.clone(), "hello".to_owned(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Rejected, "{receipt:?}");
    let oversized_text = "x".repeat(1024 * 1024 + 1);
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(accessor, session, "big".to_owned(), oversized_text.clone(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Rejected, "{receipt:?}");
    assert_eq!(turns.load(Ordering::SeqCst), 0, "no model request went out");

    // The session is still usable afterwards.
    assert_eq!(
        prompt(&mut store, &instance, session, "turn").await?,
        Disposition::Pending
    );
    let (disposition, message) = settled(&mut store, &instance, session, "turn").await?;
    assert_eq!(disposition, Disposition::Accepted, "{message:?}");
    assert_eq!(turns.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_mid_stream_provider_failure_settles_the_turn_once() -> anyhow::Result<()> {
    let turns = Arc::new(AtomicUsize::new(0));
    let state = HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(Interrupted(
        Arc::clone(&turns),
    ))));
    let Some((mut store, instance, session)) = open_session(state).await? else {
        return Ok(());
    };
    let session = session.map_err(|error| anyhow::anyhow!("open: {error:?}"))?;

    assert_eq!(
        prompt(&mut store, &instance, session, "turn").await?,
        Disposition::Pending
    );
    let (disposition, message) = settled(&mut store, &instance, session, "turn").await?;
    assert_eq!(disposition, Disposition::Accepted, "{message:?}");

    let events = replay(&mut store, &instance, session)
        .await?
        .map_err(|error| anyhow::anyhow!("replay: {error:?}"))?;
    assert!(contiguous(&events), "{events:?}");
    assert_eq!(finished_outcomes(&events), vec![TurnOutcome::Completed], "{events:?}");
    let text: String = events
        .iter()
        .filter_map(|event| match &event.event {
            Observation::TextChunk(chunk) => Some(chunk.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        turns.load(Ordering::SeqCst),
        2,
        "a mid-stream upstream failure is continued exactly once"
    );
    assert_eq!(
        text, "partialsettled",
        "the pre-cut text is kept and the one continuation is appended"
    );
    Ok(())
}
