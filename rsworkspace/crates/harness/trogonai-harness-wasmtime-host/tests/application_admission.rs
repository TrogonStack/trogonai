//! Provider-issued scheduler admissions retain turn and replay identity.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::stream;
use scheduler::{HostTransactionWithStore, HostWithStore};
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

async fn prepare(
    store: &mut wasmtime::Store<HostState>,
    call_id: &str,
    child: &str,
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
            let result = <H as scheduler::HostTransactionWithStore<HostState>>::prepare_operation(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
                operation,
                child.into(),
                0,
            )
            .await;
            accessor
                .with(|mut access| <HostState as scheduler::HostTransaction>::drop(access.get(), transaction))
                .unwrap();
            result
        })
        .await
        .map_err(Into::into)
}

#[tokio::test]
async fn ordinary_tool_history_does_not_exhaust_future_scheduler_admission() -> anyhow::Result<()> {
    let mut turns: Vec<Vec<ToolCall>> = (0..16)
        .map(|turn| {
            (0..16)
                .map(|index| {
                    call(
                        &format!("read-{turn}-{index}"),
                        "read_file",
                        serde_json::json!({"path":"note.txt"}),
                    )
                })
                .collect()
        })
        .collect();
    turns.push(vec![create("first-create", "worker")]);
    let mut store = fixture(turns).await?;
    for _ in 0..17 {
        observe_turn(&mut store).await?;
    }
    assert_eq!(
        prepare(&mut store, "first-create", "child-after-history")
            .await?
            .expect("history must leave scheduler admission available"),
        "child-after-history",
        "completed unrelated tools cannot consume scheduler provenance capacity"
    );
    Ok(())
}

#[tokio::test]
async fn a_fresh_provider_turn_can_reuse_an_ordinary_tool_call_id_for_creation() -> anyhow::Result<()> {
    let mut store = fixture(vec![
        vec![call("step-1", "read_file", serde_json::json!({"path":"note.txt"}))],
        vec![create("step-1", "worker")],
    ])
    .await?;
    observe_turn(&mut store).await?;
    observe_turn(&mut store).await?;
    assert_eq!(
        prepare(&mut store, "step-1", "fresh-child")
            .await?
            .expect("fresh turn must be admitted"),
        "fresh-child",
        "the earlier ordinary tool must not shadow the new provider turn"
    );
    Ok(())
}

#[tokio::test]
async fn first_observed_create_has_a_valid_canonical_admission() -> anyhow::Result<()> {
    let mut store = fixture(vec![vec![create("first-create", "worker")]]).await?;
    observe_turn(&mut store).await?;
    let admitted = prepare(&mut store, "first-create", "first-child")
        .await?
        .expect("observed create with a canonical reservation must be admitted");
    assert_eq!(admitted, "first-child");
    Ok(())
}

#[tokio::test]
async fn completed_reservation_epochs_cannot_be_reintroduced_by_a_guest_save() -> anyhow::Result<()> {
    let mut store = fixture(Vec::new()).await?;
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction = H::open(accessor, "root".into(), "root".into(), true).await.unwrap();
            H::load(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
            )
            .await
            .unwrap();
            let root = SessionId::new("root").unwrap();
            let mut record = Record::new(root.clone());
            let epoch = record
                .reserve_identity("retired", OperationIdentitySource::Model)
                .unwrap();
            let operation = trogonai_harness_subagent::name::OperationId::new(
                BoundOperationId::issued(
                    "retired",
                    trogonai_harness_types::operation::OperationSource::Model,
                    epoch,
                )
                .to_string(),
            )
            .unwrap();
            H::save(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
                create_store::encode_transport(&record, &root).unwrap(),
            )
            .await
            .unwrap();
            record.complete_identity(&operation).unwrap();
            H::save(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
                create_store::encode_transport(&record, &root).unwrap(),
            )
            .await
            .unwrap();
            let canonical = create_store::encode_transport(&record, &root).unwrap();
            record.outstanding_operations.push(operation);
            record.generation += 1;
            let forged = create_store::encode_transport(&record, &root).unwrap();
            create_store::decode_transport(&forged, &root).unwrap();
            assert!(matches!(
                H::save(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation,
                    forged
                )
                .await,
                Err(TransactionError::Unauthorized)
            ));
            assert_eq!(
                H::load(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation
                )
                .await
                .unwrap()
                .unwrap()
                .value,
                canonical
            );
            accessor
                .with(|mut access| <HostState as scheduler::HostTransaction>::drop(access.get(), transaction))
                .unwrap();
        })
        .await?;
    Ok(())
}

async fn retire(store: &mut wasmtime::Store<HostState>, call_id: &str) -> anyhow::Result<String> {
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction = H::open(accessor, "root".into(), "root".into(), true).await.unwrap();
            let value = H::load(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
            )
            .await
            .unwrap()
            .unwrap();
            let root = SessionId::new("root").unwrap();
            let mut record = create_store::decode_transport(&value.value, &root).unwrap();
            let epoch = record
                .outstanding_epoch_for_invocation(call_id, OperationIdentitySource::Model)
                .unwrap();
            let operation = BoundOperationId::issued(
                call_id,
                trogonai_harness_types::operation::OperationSource::Model,
                epoch,
            )
            .to_string();
            record
                .complete_identity(&trogonai_harness_subagent::name::OperationId::new(&operation).unwrap())
                .unwrap();
            H::save(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
                create_store::encode_transport(&record, &root).unwrap(),
            )
            .await
            .unwrap();
            accessor
                .with(|mut access| <HostState as scheduler::HostTransaction>::drop(access.get(), transaction))
                .unwrap();
            operation
        })
        .await
        .map_err(Into::into)
}

async fn prepare_exact_operation(
    store: &mut wasmtime::Store<HostState>,
    operation: String,
    child: &str,
) -> anyhow::Result<Result<String, TransactionError>> {
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction = H::open(accessor, "root".into(), "root".into(), true).await.unwrap();
            let result = H::prepare_operation(
                accessor,
                Resource::new_borrow(transaction.rep()),
                RecordKind::Reservation,
                operation,
                child.into(),
                0,
            )
            .await;
            accessor
                .with(|mut access| <HostState as scheduler::HostTransaction>::drop(access.get(), transaction))
                .unwrap();
            result
        })
        .await
        .map_err(Into::into)
}

#[tokio::test]
async fn a_new_stream_reuses_a_completed_subagent_id_without_reopening_its_old_operation() -> anyhow::Result<()> {
    let mut store = fixture(vec![
        vec![create("reused", "first-worker")],
        vec![create("reused", "second-worker")],
    ])
    .await?;
    observe_turn(&mut store).await?;
    let first = prepare(&mut store, "reused", "first-child")
        .await?
        .expect("first create");
    assert_eq!(first, "first-child");
    let retired = retire(&mut store, "reused").await?;
    observe_turn(&mut store).await?;
    assert!(matches!(
        prepare_exact_operation(&mut store, retired.clone(), "stale-child").await?,
        Err(TransactionError::Unauthorized)
    ));
    let second = prepare(&mut store, "reused", "second-child")
        .await?
        .expect("fresh stream issuance");
    assert_eq!(second, "second-child");
    assert!(matches!(
        prepare_exact_operation(&mut store, retired, "second-child").await?,
        Err(TransactionError::Unauthorized)
    ));
    Ok(())
}

#[tokio::test]
async fn a_provider_completion_beyond_active_admission_capacity_fails_explicitly() -> anyhow::Result<()> {
    let calls = (0..257)
        .map(|index| create(&format!("create-{index}"), "worker"))
        .collect();
    let mut store = fixture(vec![calls]).await?;
    let error = observe_turn(&mut store)
        .await
        .expect_err("capacity refusal must reach the client");
    assert!(error.to_string().contains("capacity exceeded"), "{error:?}");
    Ok(())
}

#[tokio::test]
async fn a_conflicting_completion_does_not_leave_partial_scheduler_authority() -> anyhow::Result<()> {
    let mut store = fixture(vec![vec![
        create("conflict", "first-worker"),
        create("conflict", "different-worker"),
    ]])
    .await?;
    observe_turn(&mut store)
        .await
        .expect_err("conflicting call IDs must refuse the entire completion");
    assert!(matches!(
        prepare(&mut store, "conflict", "forged-child").await?,
        Err(TransactionError::Unauthorized)
    ));
    Ok(())
}

#[tokio::test]
async fn distinct_observed_streams_keep_unissued_sibling_calls_until_canonical_reservation() -> anyhow::Result<()> {
    let mut store = fixture(vec![
        vec![create("stream-a", "worker-a")],
        vec![create("stream-b", "worker-b")],
    ])
    .await?;
    observe_turn(&mut store).await?;
    observe_turn(&mut store).await?;
    let first = prepare(&mut store, "stream-a", "child-a")
        .await?
        .expect("the first observed sibling still owns its unissued provenance");
    assert_eq!(first, "child-a");
    let second = prepare(&mut store, "stream-b", "child-b")
        .await?
        .expect("the second observed sibling owns a separate issuance");
    assert_eq!(second, "child-b");
    let first_retired = retire(&mut store, "stream-a").await?;
    let second_retired = retire(&mut store, "stream-b").await?;
    for operation in [first_retired, second_retired] {
        assert!(matches!(
            prepare_exact_operation(&mut store, operation, "replayed-child").await?,
            Err(TransactionError::Unauthorized)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn simultaneous_unissued_streams_with_the_same_call_id_fail_closed() -> anyhow::Result<()> {
    let mut store = fixture(vec![
        vec![create("ambiguous", "worker-a")],
        vec![create("ambiguous", "worker-b")],
    ])
    .await?;
    observe_turn(&mut store).await?;
    observe_turn(&mut store).await?;
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction = H::open(accessor, "root".into(), "root".into(), true).await.unwrap();
            assert!(
                H::load(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation
                )
                .await
                .unwrap()
                .is_none()
            );
            let root = SessionId::new("root").unwrap();
            let mut next = Record::new(root.clone());
            next.reserve_identity("ambiguous", OperationIdentitySource::Model)
                .unwrap();
            assert!(matches!(
                H::save(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation,
                    create_store::encode_transport(&next, &root).unwrap()
                )
                .await,
                Err(TransactionError::Unauthorized)
            ));
            assert!(
                H::load(
                    accessor,
                    Resource::new_borrow(transaction.rep()),
                    RecordKind::Reservation
                )
                .await
                .unwrap()
                .is_none()
            );
            accessor
                .with(|mut access| <HostState as scheduler::HostTransaction>::drop(access.get(), transaction))
                .unwrap();
        })
        .await?;
    Ok(())
}
