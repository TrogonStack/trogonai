//! Retired scheduler admissions leave room for later application work.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::stream;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, RequestData, RequestOptions, StreamEvent,
    ToolChoice, ToolSelection, VerifiedImages,
};
use trogonai_harness_subagent::create_store::{self, Record};
use trogonai_harness_subagent::operation::OperationIdentitySource;
use trogonai_harness_types::{
    BoundOperationId, FinishReason, Message, ModelId, ProviderCompletion, SessionId, ToolCall, ToolCallId, ToolName,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::{
    self as scheduler, RecordKind, TransactionError,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_provider::{host_provider, types as provider_types};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeSessionBackend, StoreScope, engine, provider_conversion,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{HasSelf, Resource, Source, StreamConsumer, StreamResult};

struct Provider(Mutex<VecDeque<Vec<ToolCall>>>);

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }

    async fn stream_admitted(
        &self,
        _request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let calls = self.0.lock().unwrap().pop_front().expect("provider request budget");
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                tool_calls: calls,
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            },
        )))])))
    }
}

struct Collect(tokio::sync::mpsc::UnboundedSender<Result<provider_types::StreamEvent, provider_types::ProviderError>>);

impl StreamConsumer<HostState> for Collect {
    type Item = Result<provider_types::StreamEvent, provider_types::ProviderError>;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, Self::Item>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut values = Vec::with_capacity(16);
        source.read(store, &mut values)?;
        for value in values {
            if self.0.send(value).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_string(),
    )
}

fn create(id: &str, name: &str) -> ToolCall {
    call(
        id,
        "subagent",
        serde_json::json!({"command":{"create":{"name":name,"mode":"persistent"}}}),
    )
}

async fn fixture(turns: Vec<Vec<ToolCall>>) -> anyhow::Result<wasmtime::Store<HostState>> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(SessionId::new("root")?)?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    )
    .with_store_scope(scope)
    .with_provider_service(support::host_provider_service(Arc::new(Provider(Mutex::new(
        turns.into(),
    )))));
    Ok(wasmtime::Store::new(&engine()?, state))
}

async fn observe_turn(store: &mut wasmtime::Store<HostState>) -> anyhow::Result<()> {
    let request = provider_conversion::request_to_wit(&RequestData {
        model: ModelId::new("rust/test1")?,
        instructions: Vec::new(),
        messages: vec![Message::user("Continue")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    })?;
    let events = store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as host_provider::HostWithStore<HostState>>::stream_turn(accessor, request).await
        })
        .await?
        .map_err(|error| anyhow::anyhow!("provider start: {error:?}"))?;
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    events.pipe(&mut *store, Collect(send))?;
    store
        .run_concurrent(async |_accessor| {
            let mut received = 0;
            while let Some(event) = receive.recv().await {
                event.map_err(|error| anyhow::anyhow!("provider item: {error:?}"))?;
                received += 1;
            }
            anyhow::ensure!(received == 1, "exact provider completion required");
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    Ok(())
}

#[derive(Clone, Copy)]
enum Retirement {
    Keep,
    Commit,
    Refused,
    RefusedEntry,
}

async fn prepare_and_retire(
    store: &mut wasmtime::Store<HostState>,
    call_id: &str,
    child: &str,
    retirement: Retirement,
    kind: RecordKind,
) -> anyhow::Result<Result<String, TransactionError>> {
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction =
                <H as scheduler::HostWithStore<HostState>>::open(accessor, "root".into(), "root".into(), true)
                    .await
                    .unwrap();
            let loaded = <H as scheduler::HostTransactionWithStore<HostState>>::load(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
            )
            .await
            .unwrap();
            let root = SessionId::new("root").unwrap();
            let mut reservations = loaded.map_or_else(
                || Record::new(root.clone()),
                |value| create_store::decode_transport(&value.value, &root).unwrap(),
            );
            let epoch = reservations
                .reserve_identity(call_id, OperationIdentitySource::Model)
                .unwrap();
            let operation = BoundOperationId::issued(
                call_id,
                trogonai_harness_types::operation::OperationSource::Model,
                epoch,
            )
            .to_string();
            <H as scheduler::HostTransactionWithStore<HostState>>::save(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
                create_store::encode_transport(&reservations, &root).unwrap(),
            )
            .await
            .unwrap();
            let managed_lock = if matches!(kind, RecordKind::Managed) {
                Some(
                    <H as scheduler::HostTransactionWithStore<HostState>>::acquire_lock(
                        accessor,
                        Resource::new_borrow(transaction.rep()),
                        RecordKind::Managed,
                    )
                    .await
                    .unwrap(),
                )
            } else {
                None
            };
            let result = <H as scheduler::HostTransactionWithStore<HostState>>::prepare_operation(
                accessor,
                Resource::new_borrow(transaction.rep()),
                kind,
                operation.clone(),
                child.into(),
                0,
            )
            .await;
            if result.is_ok() && !matches!(retirement, Retirement::Keep) {
                let loaded = <H as scheduler::HostTransactionWithStore<HostState>>::load(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation,
                )
                .await
                .unwrap()
                .unwrap();
                let mut reservations = create_store::decode_transport(&loaded.value, &root).unwrap();
                reservations
                    .complete_identity(&trogonai_harness_subagent::name::OperationId::new(&operation).unwrap())
                    .unwrap();
                if matches!(retirement, Retirement::Refused) {
                    reservations.identity_epoch_high = 0;
                    reservations.generation = 0;
                }
                if matches!(retirement, Retirement::RefusedEntry) {
                    reservations
                        .append(create_store::Entry {
                            operation_id: trogonai_harness_subagent::name::OperationId::new(&operation).unwrap(),
                            request_fingerprint:
                                trogonai_harness_subagent::fingerprint::RequestFingerprint::from_digest(
                                    trogonai_harness_types::ContentHash::from_bytes([0; 32]),
                                ),
                            child_id: SessionId::new("unadmitted-child").unwrap(),
                        })
                        .unwrap();
                }
                let saved = <H as scheduler::HostTransactionWithStore<HostState>>::save(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation,
                    create_store::encode_transport(&reservations, &root).unwrap(),
                )
                .await;
                if matches!(retirement, Retirement::Refused | Retirement::RefusedEntry) {
                    assert!(matches!(saved, Err(TransactionError::Unauthorized)));
                    let unchanged = <H as scheduler::HostTransactionWithStore<HostState>>::load(
                        accessor,
                        Resource::new_borrow(transaction.rep()),
                        RecordKind::Reservation,
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    assert_eq!(
                        unchanged.value, loaded.value,
                        "a refused save must preserve the canonical record"
                    );
                } else {
                    saved.unwrap();
                }
                let replay = <H as scheduler::HostTransactionWithStore<HostState>>::prepare_operation(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    kind,
                    operation,
                    child.into(),
                    0,
                )
                .await;
                assert!(
                    match retirement {
                        Retirement::Refused | Retirement::RefusedEntry => replay.as_ref().is_ok_and(|id| id == child),
                        Retirement::Commit => matches!(replay, Err(TransactionError::Unauthorized)),
                        Retirement::Keep => unreachable!(),
                    },
                    "only a successfully persisted retirement can revoke its admission"
                );
            }
            if let Some(lock) = managed_lock {
                accessor
                    .with(|mut access| <HostState as scheduler::HostScopeLock>::drop(access.get(), lock))
                    .unwrap();
            }
            accessor
                .with(|mut access| <HostState as scheduler::HostTransaction>::drop(access.get(), transaction))
                .unwrap();
            result
        })
        .await
        .map_err(Into::into)
}

#[tokio::test]
async fn retired_pristine_creates_do_not_exhaust_application_authority() -> anyhow::Result<()> {
    const ATTEMPTS: usize = 257;
    let mut turns: Vec<_> = (0..ATTEMPTS)
        .map(|index| vec![create(&format!("create-{index}"), &format!("worker-{index}"))])
        .collect();
    turns.insert(0, vec![create("held-create", "held-worker")]);
    let mut store = fixture(turns).await?;
    observe_turn(&mut store).await?;
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-create",
            "held-child",
            Retirement::Keep,
            RecordKind::Reservation
        )
        .await?
        .unwrap(),
        "held-child"
    );
    for index in 0..ATTEMPTS {
        observe_turn(&mut store).await?;
        let child = format!("cancelled-child-{index}");
        let admitted = prepare_and_retire(
            &mut store,
            &format!("create-{index}"),
            &child,
            Retirement::Commit,
            RecordKind::Reservation,
        )
        .await?;
        assert_eq!(
            admitted.expect("retired pristine work must release receipt/admission capacity"),
            child,
            "attempt {index}"
        );
    }
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-create",
            "held-child",
            Retirement::Keep,
            RecordKind::Reservation
        )
        .await?
        .unwrap(),
        "held-child",
        "live sibling remains admitted after compaction"
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_retirement_does_not_revoke_the_canonical_live_admission() -> anyhow::Result<()> {
    let mut store = fixture(vec![vec![create("held-create", "held-worker")]]).await?;
    observe_turn(&mut store).await?;
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-create",
            "held-child",
            Retirement::Refused,
            RecordKind::Reservation
        )
        .await?
        .unwrap(),
        "held-child"
    );
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-create",
            "held-child",
            Retirement::Commit,
            RecordKind::Reservation
        )
        .await?
        .unwrap(),
        "held-child"
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_child_entry_does_not_retire_the_still_live_provider_admission() -> anyhow::Result<()> {
    let mut store = fixture(vec![vec![create("held-create", "held-worker")]]).await?;
    observe_turn(&mut store).await?;
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-create",
            "held-child",
            Retirement::RefusedEntry,
            RecordKind::Reservation,
        )
        .await?
        .unwrap(),
        "held-child"
    );
    Ok(())
}

#[tokio::test]
async fn retired_pristine_managed_prepares_do_not_exhaust_startup_authority() -> anyhow::Result<()> {
    const ATTEMPTS: usize = 257;
    let mut turns: Vec<_> = (0..ATTEMPTS)
        .map(|index| {
            vec![call(
                &format!("managed-{index}"),
                "subagent",
                serde_json::json!({"request":{"action":"run","task":"Return a short answer"}}),
            )]
        })
        .collect();
    turns.insert(
        0,
        vec![call(
            "held-managed",
            "subagent",
            serde_json::json!({"request":{"action":"run","task":"Preserve the pending sibling"}}),
        )],
    );
    let mut store = fixture(turns).await?;
    observe_turn(&mut store).await?;
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-managed",
            "held-managed-child",
            Retirement::Keep,
            RecordKind::Managed
        )
        .await?
        .unwrap(),
        "held-managed-child"
    );
    for index in 0..ATTEMPTS {
        observe_turn(&mut store).await?;
        let child = format!("aborted-managed-{index}");
        let result = prepare_and_retire(
            &mut store,
            &format!("managed-{index}"),
            &child,
            Retirement::Commit,
            RecordKind::Managed,
        )
        .await?;
        assert_eq!(
            result.unwrap_or_else(|error| panic!(
                "managed attempt {index}: retired unpublished work must release startup capacity: {error:?}"
            )),
            child
        );
    }
    assert_eq!(
        prepare_and_retire(
            &mut store,
            "held-managed",
            "held-managed-child",
            Retirement::Keep,
            RecordKind::Managed
        )
        .await?
        .unwrap(),
        "held-managed-child",
        "a live managed sibling keeps exact startup authority"
    );
    Ok(())
}
