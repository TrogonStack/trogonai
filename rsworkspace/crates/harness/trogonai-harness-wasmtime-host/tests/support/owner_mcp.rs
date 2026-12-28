use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::mpsc;
use trogonai_harness_wasmtime_host::mcp_broker::{
    BrokerReply, BrokerRequest, McpBrokerHandle, OwnerChangeEvent, OwnerOperationEvent, OwnerSearchResult,
    OwnerSelectedTool, PendingInputData, SelectionId,
};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::{
    client::{
        self, HostBroker, HostBrokerWithStore, HostPendingInput, HostPendingInputWithStore, HostSelectedTool,
        HostSelectedToolWithStore, HostWithStore,
    },
    types,
};
use trogonai_harness_wasmtime_host::mcp_events::{BrokerEpoch, DeliveryError, EventSink, StreamCancellation};
use trogonai_harness_wasmtime_host::{HostState, engine};
use wasmtime::StoreContextMut;
use wasmtime::component::{HasSelf, Resource, Source, StreamConsumer, StreamResult};

type H = HasSelf<HostState>;
type CallSink = EventSink<Result<OwnerOperationEvent, client::BrokerError>>;
type WatchSink = EventSink<Result<OwnerChangeEvent, client::BrokerError>>;
const WAIT: Duration = crate::support::HANG_GUARD;

fn capacity(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap()
}

fn selected(id: u64) -> OwnerSelectedTool {
    OwnerSelectedTool {
        id: SelectionId::new(id),
        info: client::SelectedToolInfo {
            advertised_name: "offline_echo".into(),
            server: server(),
            definition: types::McpTool {
                name: "echo".into(),
                title: None,
                description: "Offline echo".into(),
                input_schema_json: "{}".into(),
                output_schema_json: None,
                icons_json: None,
                annotations_json: None,
                metadata_json: None,
            },
            runtime_generation: 1,
            connection_generation: 2,
            catalog_generation: 3,
            auth_generation: 4,
            authority_id: id,
            definition_digest: vec![42; 32],
        },
        advertisement: client::Advertisement::Selected(client::AdvertisementPayload {
            model_output: "Offline echo".into(),
            notice: None,
        }),
    }
}

fn server() -> client::ServerId {
    client::ServerId {
        value: "offline".into(),
    }
}

fn filter() -> client::WatchFilter {
    client::WatchFilter {
        catalogs: vec![client::CatalogKind::Tools],
        resource_uris: Vec::new(),
    }
}

fn progress() -> Result<OwnerOperationEvent, client::BrokerError> {
    Ok(OwnerOperationEvent::UrlCompletion)
}

fn change() -> Result<OwnerChangeEvent, client::BrokerError> {
    Ok(OwnerChangeEvent {
        server: server(),
        connection_generation: 2,
        catalog_generation: 3,
        auth_generation: 4,
        value: client::Change::Catalog(client::CatalogKind::Tools),
    })
}

struct InputCapture(mpsc::UnboundedSender<Resource<client::PendingInput>>);

impl StreamConsumer<HostState> for InputCapture {
    type Item = Result<client::OperationEvent, client::BrokerError>;

    fn poll_consume(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, Self::Item>,
        _: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut values = Vec::with_capacity(1);
        source.read(store, &mut values)?;
        let received = !values.is_empty();
        for value in values {
            match value {
                Ok(client::OperationEvent::InputRequired(input)) => self.0.send(input).unwrap(),
                value => panic!("expected retained pending input, got {value:?}"),
            }
        }
        Poll::Ready(Ok(if received {
            StreamResult::Dropped
        } else {
            StreamResult::Completed
        }))
    }
}

#[tokio::test]
async fn offline_mcp_resources_cancel_and_drop_repeatedly_without_cancelling_a_sibling() -> anyhow::Result<()> {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(1));
    let (call_tx, mut calls) = mpsc::unbounded_channel::<CallSink>();
    let (watch_tx, mut watches) = mpsc::unbounded_channel::<WatchSink>();
    let task = tokio::spawn(async move {
        let mut next = 0;
        while let Some(command) = owner.recv().await {
            let (request, reply) = command.into_parts();
            let result = match request {
                BrokerRequest::SearchTools { limit, .. } => {
                    assert_eq!(limit, 2);
                    next += 2;
                    BrokerReply::Search(OwnerSearchResult {
                        model_output: "two tools".into(),
                        notice: None,
                        selected_tools: vec![selected(next - 1), selected(next)],
                    })
                }
                BrokerRequest::SelectTool { .. } => {
                    next += 1;
                    BrokerReply::Selected(Box::new(Some(selected(next))))
                }
                BrokerRequest::Call { operation, events, .. } => {
                    events
                        .try_send(Ok(OwnerOperationEvent::InputRequired(PendingInputData {
                            operation,
                            epoch: BrokerEpoch {
                                runtime: 1,
                                connection: 2,
                                client: 3,
                                catalog: 4,
                                request: 5,
                                authentication: 6,
                            },
                            requests: vec![types::ElicitationRequest {
                                id: "question".into(),
                                message: "Continue?".into(),
                                input: types::ElicitationInput::Form("{}".into()),
                            }],
                        })))
                        .unwrap_or_else(|_| panic!("first event must fit"));
                    call_tx.send(events).unwrap();
                    BrokerReply::Accepted
                }
                BrokerRequest::Watch { events, .. } => {
                    watch_tx.send(events).unwrap();
                    BrokerReply::Accepted
                }
                BrokerRequest::Configured => BrokerReply::Configured(Vec::new()),
                BrokerRequest::Respond { .. } => {
                    panic!("cancelled/dropped input must never reach owner")
                }
                _ => panic!("unexpected offline request"),
            };
            let _ = reply.send(Ok(result));
        }
    });
    let mut store = wasmtime::Store::new(&engine()?, HostState::in_memory().with_mcp_broker(broker));
    let sibling = store
        .run_concurrent(async |accessor| {
            let broker = H::open(accessor).await.unwrap();
            let stream = H::watch(accessor, Resource::new_borrow(broker.rep()), server(), filter())
                .await
                .unwrap();
            (broker, stream)
        })
        .await?;
    let sibling_sink = watches.recv().await.unwrap();
    let sibling_cancel = sibling_sink.cancellation();
    for cycle in 0..24 {
        let (input_tx, mut input_rx) = mpsc::unbounded_channel();
        let cancel = tokio::time::timeout(
            WAIT,
            store.run_concurrent(async |accessor| {
                let broker = H::open(accessor).await.unwrap();
                let search = H::search_tools(accessor, Resource::new_borrow(broker.rep()), "echo".into(), 2)
                    .await
                    .unwrap();
                assert_eq!(search.selected_tools.len(), 2);
                for tool in search.selected_tools {
                    let rep = tool.rep();
                    accessor
                        .with(|mut access| HostSelectedTool::drop(access.get(), tool))
                        .unwrap();
                    assert!(matches!(
                        H::advertise(accessor, Resource::new_borrow(rep)).await,
                        Err(client::BrokerError::Conflict)
                    ));
                }
                let selected = H::select_tool(accessor, Resource::new_borrow(broker.rep()), server(), "echo".into())
                    .await
                    .unwrap()
                    .unwrap();
                let stream = H::call(
                    accessor,
                    Resource::new_borrow(selected.rep()),
                    "{}".into(),
                    client::CallMeta {
                        traceparent: None,
                        idempotency_key: None,
                    },
                )
                .await
                .unwrap();
                let call_sink = calls.recv().await.unwrap();
                assert!(matches!(
                    call_sink.try_send(progress()),
                    Err(DeliveryError::Overflow(_))
                ));
                let call_cancel = call_sink.cancellation();
                accessor
                    .with(|mut access| stream.pipe(&mut access, InputCapture(input_tx)))
                    .unwrap();
                let pending = input_rx.recv().await.unwrap();
                let rep = pending.rep();
                assert_eq!(
                    accessor
                        .with(|mut access| HostPendingInput::requests(access.get(), Resource::new_borrow(rep)))
                        .len(),
                    1
                );
                if cycle % 2 == 0 {
                    accessor.with(|mut access| HostPendingInput::cancel(access.get(), Resource::new_borrow(rep)));
                }
                accessor
                    .with(|mut access| HostPendingInput::drop(access.get(), pending))
                    .unwrap();
                assert!(matches!(
                    H::respond(accessor, Resource::new_borrow(rep), Vec::new()).await,
                    Err(client::BrokerError::Conflict)
                ));
                let mut watch = H::watch(accessor, Resource::new_borrow(broker.rep()), server(), filter())
                    .await
                    .unwrap();
                let watch_sink = watches.recv().await.unwrap();
                let watch_cancel = watch_sink.cancellation();
                assert!(watch_sink.try_send(change()).is_ok());
                assert!(matches!(watch_sink.try_send(change()), Err(DeliveryError::Overflow(_))));
                watch.close_with(accessor).unwrap();
                accessor
                    .with(|mut access| HostSelectedTool::drop(access.get(), selected))
                    .unwrap();
                let rep = broker.rep();
                accessor
                    .with(|mut access| HostBroker::drop(access.get(), broker))
                    .unwrap();
                assert!(matches!(
                    H::configured(accessor, Resource::new_borrow(rep)).await,
                    Err(client::BrokerError::Conflict)
                ));
                (call_cancel, watch_cancel)
            }),
        )
        .await??;
        tokio::time::timeout(
            WAIT,
            store.run_concurrent(async |_| {
                cancel.0.cancelled().await;
                cancel.1.cancelled().await;
            }),
        )
        .await??;
        let live = store.data().service_resource_snapshot()?;
        assert_eq!((live.mcp_brokers, live.mcp_selected, live.mcp_pending), (1, 0, 0));
        assert!(
            !sibling_cancel.is_cancelled(),
            "cycle {cycle} cancelled unrelated subscription"
        );
    }
    assert!(sibling_sink.try_send(change()).is_ok());
    let (broker, mut stream) = sibling;
    stream.close(&mut store)?;
    HostBroker::drop(store.data_mut(), broker)?;
    tokio::time::timeout(WAIT, store.run_concurrent(async |_| sibling_cancel.cancelled().await)).await??;
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    drop((store, sibling_sink));
    tokio::time::timeout(WAIT, task).await??;
    Ok(())
}

#[tokio::test]
async fn offline_mcp_operation_stream_drop_cancels_owner_callbacks_at_capacity() -> anyhow::Result<()> {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(1), capacity(1));
    for _ in 0..24 {
        let operation = trogonai_harness_wasmtime_host::mcp_events::OperationIdentity {
            server: trogonai_harness_wasmtime_host::mcp_events::ServerIdentity::new("offline"),
            request: trogonai_harness_wasmtime_host::mcp_events::RequestIdentity::new(1),
        };
        let client = broker.call(
            SelectionId::new(1),
            operation,
            "{}".into(),
            client::CallMeta {
                traceparent: None,
                idempotency_key: None,
            },
        );
        let native = async {
            let (request, reply) = owner.recv().await.unwrap().into_parts();
            let BrokerRequest::Call { events, .. } = request else {
                panic!("call expected")
            };
            events.try_send(progress()).unwrap_or_else(|_| panic!("first fits"));
            assert!(matches!(events.try_send(progress()), Err(DeliveryError::Overflow(_))));
            reply
                .send(Ok(BrokerReply::Accepted))
                .unwrap_or_else(|_| panic!("live caller"));
            events
        };
        let (stream, sink) = tokio::join!(client, native);
        let stream = stream.unwrap();
        let cancellation: StreamCancellation = sink.cancellation();
        drop(stream);
        tokio::time::timeout(WAIT, cancellation.cancelled()).await?;
        assert!(matches!(sink.try_send(progress()), Err(DeliveryError::Cancelled(_))));
    }
    drop(owner);
    assert!(matches!(
        broker.request(BrokerRequest::Configured).await,
        Err(client::BrokerError::Unavailable)
    ));
    Ok(())
}
