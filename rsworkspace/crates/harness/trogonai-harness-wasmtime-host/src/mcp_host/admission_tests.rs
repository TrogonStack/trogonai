//! Unit tests.

use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use wasmtime::component::{HasSelf, Resource, Source, StreamConsumer, StreamReader, StreamResult};
use wasmtime::{Store, StoreContextMut};

use super::*;
use crate::mcp_broker::{BrokerReply, BrokerRequest, McpBrokerOwner, OwnerSearchResult, SelectionId};
use crate::mcp_client_component::trogonstack::trogonai_mcp::types;
use crate::mcp_events::{BrokerEpoch, DeliveryError, EventSink};

type OperationItem = Result<client::OperationEvent, client::BrokerError>;
type OwnerSink = EventSink<Result<OwnerOperationEvent, client::BrokerError>>;

pub(super) fn fixture() -> (Store<HostState>, McpBrokerOwner) {
    let (broker, owner) = McpBrokerHandle::channel(
        NonZeroUsize::new(4).expect("command capacity"),
        NonZeroUsize::new(256).expect("event capacity"),
    );
    let engine = crate::engine().expect("component engine");
    (
        crate::store(&engine, HostState::default().with_mcp_broker(broker)),
        owner,
    )
}

pub(super) async fn open(store: &mut Store<HostState>) -> Result<Resource<client::Broker>, client::BrokerError> {
    store
        .run_concurrent(async |accessor| <HasSelf<HostState> as client::HostWithStore<HostState>>::open(accessor).await)
        .await
        .expect("host execution")
}

fn tool(id: u64) -> OwnerSelectedTool {
    OwnerSelectedTool {
        id: SelectionId::new(id),
        info: client::SelectedToolInfo {
            advertised_name: format!("docs_search_{id}"),
            server: client::ServerId {
                value: "docs".to_owned(),
            },
            definition: types::McpTool {
                name: "search".to_owned(),
                title: None,
                description: "Search documentation".to_owned(),
                input_schema_json: r#"{"type":"object"}"#.to_owned(),
                output_schema_json: None,
                icons_json: None,
                annotations_json: None,
                metadata_json: None,
            },
            runtime_generation: 1,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
            authority_id: 1,
            definition_digest: vec![0; 32],
        },
        advertisement: client::Advertisement::Selected(client::AdvertisementPayload {
            model_output: "documentation search".to_owned(),
            notice: None,
        }),
    }
}

async fn search(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
    count: usize,
) -> Result<client::SearchResult, client::BrokerError> {
    let call = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::search_tools(
            accessor,
            Resource::new_borrow(broker),
            "docs".to_owned(),
            u32::try_from(count).expect("small search"),
        )
        .await
    });
    let reply = async {
        let envelope = owner.recv().await.expect("search command");
        assert!(matches!(envelope.request(), BrokerRequest::SearchTools { .. }));
        envelope.respond(Ok(BrokerReply::Search(OwnerSearchResult {
            model_output: "documentation search".to_owned(),
            notice: None,
            selected_tools: (0..count).map(|id| tool(id as u64)).collect(),
        })));
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(call, reply) })
        .await
        .expect("search completes");
    result.expect("host execution")
}

pub(super) async fn select(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
) -> Result<Option<Resource<client::SelectedTool>>, client::BrokerError> {
    let call = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::select_tool(
            accessor,
            Resource::new_borrow(broker),
            client::ServerId {
                value: "docs".to_owned(),
            },
            "search".to_owned(),
        )
        .await
    });
    let reply = async {
        let envelope = owner.recv().await.expect("select command");
        assert!(matches!(envelope.request(), BrokerRequest::SelectTool { .. }));
        envelope.respond(Ok(BrokerReply::Selected(Box::new(Some(tool(900))))));
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(call, reply) })
        .await
        .expect("selection completes");
    result.expect("host execution")
}

async fn feature(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
) -> (StreamReader<OperationItem>, OwnerSink) {
    let call = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::feature(
            accessor,
            Resource::new_borrow(broker),
            client::ServerId {
                value: "docs".to_owned(),
            },
            client::FeatureRequest::ListResources(None),
        )
        .await
    });
    let reply = async {
        let envelope = owner.recv().await.expect("feature command");
        let (request, reply) = envelope.into_parts();
        let BrokerRequest::Feature { events, .. } = request else {
            panic!("expected feature command");
        };
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        events
    };
    let (result, events) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(call, reply) })
        .await
        .expect("feature completes");
    (result.expect("host execution").expect("feature stream"), events)
}

pub(super) fn input() -> PendingInputData {
    PendingInputData {
        operation: OperationIdentity {
            server: ServerIdentity::new("docs"),
            request: RequestIdentity::new(1),
        },
        epoch: BrokerEpoch {
            runtime: 1,
            connection: 1,
            client: 1,
            catalog: 1,
            request: 1,
            authentication: 1,
        },
        requests: Vec::new(),
    }
}

struct Forward(UnboundedSender<OperationItem>);

impl StreamConsumer<HostState> for Forward {
    type Item = OperationItem;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, OperationItem>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(16);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

async fn receive(store: &mut Store<HostState>, receiver: &mut UnboundedReceiver<OperationItem>) -> OperationItem {
    tokio::time::timeout(
        Duration::from_secs(5),
        store.run_concurrent(async |_| receiver.recv().await.expect("operation event")),
    )
    .await
    .expect("event arrives")
    .expect("host execution")
}

#[tokio::test]
async fn broker_capacity_preserves_live_handles_and_recovers_after_drop() {
    let (mut store, _owner) = fixture();
    let mut handles = Vec::new();
    for _ in 0..64 {
        handles.push(open(&mut store).await.expect("broker within capacity"));
    }
    let next = store.data().mcp_resources.next;
    assert!(matches!(open(&mut store).await, Err(client::BrokerError::Overflow)));
    assert_eq!(store.data().mcp_resources.brokers.len(), 64);
    assert_eq!(store.data().mcp_resources.next, next);
    let retained = handles[1].rep();
    assert!(super::broker(store.data_mut(), Resource::new_borrow(retained)).is_ok());
    <HostState as client::HostBroker>::drop(store.data_mut(), handles.remove(0)).expect("drop broker");
    open(&mut store).await.expect("drop restores capacity");
    assert_eq!(store.data().mcp_resources.brokers.len(), 64);
    assert!(super::broker(store.data_mut(), Resource::new_borrow(retained)).is_ok());
}

#[tokio::test]
async fn refused_search_is_atomic_and_selected_drop_restores_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    let mut retained = search(&mut store, &mut owner, broker, 255)
        .await
        .expect("selected within capacity")
        .selected_tools;
    let first = retained[0].rep();
    let next = store.data().mcp_resources.next;
    assert!(matches!(
        search(&mut store, &mut owner, broker, 2).await,
        Err(client::BrokerError::Overflow)
    ));
    assert_eq!(store.data().mcp_resources.selected.len(), 255);
    assert_eq!(store.data().mcp_resources.next, next);
    assert_eq!(
        <HostState as client::HostSelectedTool>::describe(store.data_mut(), Resource::new_borrow(first))
            .advertised_name,
        "docs_search_0"
    );
    select(&mut store, &mut owner, broker)
        .await
        .expect("last selected slot")
        .expect("selection");
    assert!(matches!(
        select(&mut store, &mut owner, broker).await,
        Err(client::BrokerError::Overflow)
    ));
    assert_eq!(store.data().mcp_resources.selected.len(), 256);
    <HostState as client::HostSelectedTool>::drop(store.data_mut(), retained.remove(0)).expect("drop selected tool");
    assert_eq!(
        search(&mut store, &mut owner, broker, 1)
            .await
            .expect("drop restores selected slot")
            .selected_tools
            .len(),
        1
    );
    assert_eq!(store.data().mcp_resources.selected.len(), 256);
}

#[tokio::test]
async fn search_id_exhaustion_is_atomic_without_reusing_live_resources() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    let retained = search(&mut store, &mut owner, broker, 1)
        .await
        .expect("retained selection")
        .selected_tools
        .remove(0);
    store.data_mut().mcp_resources.next = u32::MAX - 1;
    assert!(matches!(
        search(&mut store, &mut owner, broker, 2).await,
        Err(client::BrokerError::Unavailable)
    ));
    assert_eq!(store.data().mcp_resources.next, u32::MAX - 1);
    assert_eq!(store.data().mcp_resources.selected.len(), 1);
    assert!(store.data().mcp_resources.selected.contains_key(&retained.rep()));
    let last = search(&mut store, &mut owner, broker, 1).await.expect("last id");
    assert_eq!(last.selected_tools[0].rep(), u32::MAX);
    assert_eq!(store.data().mcp_resources.next, u32::MAX);
    assert!(
        search(&mut store, &mut owner, broker, 0)
            .await
            .expect("empty search needs no id")
            .selected_tools
            .is_empty()
    );
    assert!(matches!(
        select(&mut store, &mut owner, broker).await,
        Err(client::BrokerError::Unavailable)
    ));
    assert_eq!(store.data().mcp_resources.selected.len(), 2);
}

#[tokio::test]
async fn pending_overflow_cancels_its_stream_and_cancel_restores_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    let (stream, events) = feature(&mut store, &mut owner, broker).await;
    let cancellation = events.cancellation();
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).expect("pipe operation");
    for _ in 0..128 {
        assert!(events.try_send(Ok(OwnerOperationEvent::InputRequired(input()))).is_ok());
    }
    let mut retained = Vec::new();
    for _ in 0..128 {
        let Ok(client::OperationEvent::InputRequired(resource)) = receive(&mut store, &mut receiver).await else {
            panic!("expected admitted input");
        };
        retained.push(resource);
    }
    assert_eq!(store.data().mcp_resources.pending.len(), 128);
    assert!(!cancellation.is_cancelled());
    let next = store.data().mcp_resources.next;
    assert!(events.try_send(Ok(OwnerOperationEvent::InputRequired(input()))).is_ok());
    assert!(matches!(
        receive(&mut store, &mut receiver).await,
        Err(client::BrokerError::Overflow)
    ));
    assert!(cancellation.is_cancelled());
    assert!(matches!(
        events.try_send(Ok(OwnerOperationEvent::UrlCompletion)),
        Err(DeliveryError::Cancelled(_))
    ));
    assert_eq!(store.data().mcp_resources.pending.len(), 128);
    assert_eq!(store.data().mcp_resources.next, next);
    <HostState as client::HostPendingInput>::cancel(store.data_mut(), retained.remove(0));
    assert_eq!(store.data().mcp_resources.pending.len(), 127);
    let (stream, replacement_events) = feature(&mut store, &mut owner, broker).await;
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).expect("pipe replacement");
    assert!(
        replacement_events
            .try_send(Ok(OwnerOperationEvent::InputRequired(input())))
            .is_ok()
    );
    assert!(matches!(
        receive(&mut store, &mut receiver).await,
        Ok(client::OperationEvent::InputRequired(_))
    ));
    assert_eq!(store.data().mcp_resources.pending.len(), 128);
    <HostState as client::HostPendingInput>::drop(store.data_mut(), retained.remove(0)).expect("drop pending input");
    assert_eq!(store.data().mcp_resources.pending.len(), 127);
}

#[tokio::test]
async fn pending_id_exhaustion_cancels_the_stream_and_preserves_unavailability() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    let (stream, events) = feature(&mut store, &mut owner, broker).await;
    let cancellation = events.cancellation();
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).expect("pipe operation");
    store.data_mut().mcp_resources.next = u32::MAX;
    assert!(events.try_send(Ok(OwnerOperationEvent::InputRequired(input()))).is_ok());
    assert!(matches!(
        receive(&mut store, &mut receiver).await,
        Err(client::BrokerError::Unavailable)
    ));
    assert!(cancellation.is_cancelled());
    assert!(store.data().mcp_resources.pending.is_empty());
    assert_eq!(store.data().mcp_resources.next, u32::MAX);
}

const METADATA_TEST_BUDGET: usize = 8 * 1024 * 1024;

fn reserved_metadata(capacity: usize, text: &str) -> String {
    let mut value = String::with_capacity(capacity);
    value.push_str(text);
    value
}

async fn select_metadata(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
    value: OwnerSelectedTool,
) -> Result<Option<Resource<client::SelectedTool>>, client::BrokerError> {
    let call = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::select_tool(
            accessor,
            Resource::new_borrow(broker),
            client::ServerId {
                value: "docs".to_owned(),
            },
            "search".to_owned(),
        )
        .await
    });
    let reply = async {
        let envelope = owner.recv().await.expect("select command");
        assert!(matches!(envelope.request(), BrokerRequest::SelectTool { .. }));
        envelope.respond(Ok(BrokerReply::Selected(Box::new(Some(value)))));
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(call, reply) })
        .await
        .expect("metadata selection completes");
    result.expect("host execution")
}

async fn search_metadata(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
    values: Vec<OwnerSelectedTool>,
) -> Result<client::SearchResult, client::BrokerError> {
    let limit = u32::try_from(values.len()).expect("small search");
    let call = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::search_tools(
            accessor,
            Resource::new_borrow(broker),
            "docs".to_owned(),
            limit,
        )
        .await
    });
    let reply = async {
        let envelope = owner.recv().await.expect("search command");
        assert!(matches!(envelope.request(), BrokerRequest::SearchTools { .. }));
        envelope.respond(Ok(BrokerReply::Search(OwnerSearchResult {
            model_output: "documentation search".to_owned(),
            notice: None,
            selected_tools: values,
        })));
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(call, reply) })
        .await
        .expect("metadata search completes");
    result.expect("host execution")
}

#[tokio::test]
async fn selected_metadata_counts_every_retained_allocation_capacity() {
    type Field = (&'static str, fn(&mut OwnerSelectedTool, String));
    let fields: [Field; 15] = [
        ("advertised name", |v, s| v.info.advertised_name = s),
        ("server name", |v, s| v.info.server.value = s),
        ("tool name", |v, s| v.info.definition.name = s),
        ("title", |v, s| v.info.definition.title = Some(s)),
        ("description", |v, s| v.info.definition.description = s),
        ("input schema", |v, s| v.info.definition.input_schema_json = s),
        ("output schema", |v, s| v.info.definition.output_schema_json = Some(s)),
        ("icons", |v, s| v.info.definition.icons_json = Some(s)),
        ("annotations", |v, s| v.info.definition.annotations_json = Some(s)),
        ("metadata", |v, s| v.info.definition.metadata_json = Some(s)),
        ("digest", |v, s| {
            let mut bytes = s.into_bytes();
            bytes.resize(32, 0);
            v.info.definition_digest = bytes;
        }),
        ("selected projection", |v, s| {
            v.advertisement = client::Advertisement::Selected(client::AdvertisementPayload {
                model_output: s,
                notice: None,
            })
        }),
        ("selected notice", |v, s| {
            v.advertisement = client::Advertisement::Selected(client::AdvertisementPayload {
                model_output: String::new(),
                notice: Some(s),
            })
        }),
        ("rejected projection", |v, s| {
            v.advertisement = client::Advertisement::Rejected(client::AdvertisementPayload {
                model_output: s,
                notice: None,
            })
        }),
        ("rejected notice", |v, s| {
            v.advertisement = client::Advertisement::Rejected(client::AdvertisementPayload {
                model_output: String::new(),
                notice: Some(s),
            })
        }),
    ];
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    for (name, assign) in fields {
        let mut value = tool(1);
        let text = match name {
            "advertised name" => "docs_search_1",
            "server name" => "docs",
            "tool name" => "search",
            "input schema" | "output schema" => r#"{"type":"object"}"#,
            "icons" => "[]",
            "annotations" | "metadata" => "{}",
            _ => "Search",
        };
        assign(&mut value, reserved_metadata(METADATA_TEST_BUDGET, text));
        let next = store.data().mcp_resources.next;
        assert!(
            matches!(
                select_metadata(&mut store, &mut owner, broker, value).await,
                Err(client::BrokerError::Overflow)
            ),
            "{name} spare capacity must count"
        );
        assert!(store.data().mcp_resources.selected.is_empty(), "{name}");
        assert_eq!(store.data().mcp_resources.next, next, "{name}");
    }
}

#[tokio::test]
async fn selected_metadata_refuses_atomic_batches_and_drop_restores_bytes() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    let mut retained = tool(10);
    retained.info.definition.description = reserved_metadata(3 * 1024 * 1024, "Search");
    retained.info.definition.output_schema_json = Some(reserved_metadata(2 * 1024 * 1024, r#"{"type":"object"}"#));
    let retained = select_metadata(&mut store, &mut owner, broker, retained)
        .await
        .expect("five MiB fits")
        .expect("selection");
    let first = retained.rep();
    let mut batch_a = tool(20);
    batch_a.info.definition.description = reserved_metadata(2 * 1024 * 1024, "Search");
    let mut batch_b = tool(21);
    batch_b.info.definition.description = reserved_metadata(2 * 1024 * 1024, "Search");
    let next = store.data().mcp_resources.next;
    assert!(matches!(
        search_metadata(&mut store, &mut owner, broker, vec![batch_a, batch_b]).await,
        Err(client::BrokerError::Overflow)
    ));
    assert_eq!(store.data().mcp_resources.selected.len(), 1);
    assert_eq!(store.data().mcp_resources.next, next);
    assert_eq!(
        <HostState as client::HostSelectedTool>::describe(store.data_mut(), Resource::new_borrow(first))
            .advertised_name,
        "docs_search_10"
    );
    let mut oversized = tool(30);
    oversized.info.definition.title = Some(reserved_metadata(3 * 1024 * 1024, "Search"));
    oversized.advertisement = client::Advertisement::Rejected(client::AdvertisementPayload {
        model_output: reserved_metadata(3 * 1024 * 1024, "Unavailable"),
        notice: Some(reserved_metadata(3 * 1024 * 1024, "Notice")),
    });
    assert!(matches!(
        select_metadata(&mut store, &mut owner, broker, oversized).await,
        Err(client::BrokerError::Overflow)
    ));
    assert_eq!(store.data().mcp_resources.next, next);
    <HostState as client::HostSelectedTool>::drop(store.data_mut(), retained).expect("drop selection");
    let mut replacement = tool(40);
    replacement.info.definition.description = reserved_metadata(5 * 1024 * 1024, "Search");
    select_metadata(&mut store, &mut owner, broker, replacement)
        .await
        .expect("drop restores metadata capacity")
        .expect("replacement selection");
    assert_eq!(store.data().mcp_resources.selected.len(), 1);
}

fn pending_metadata_field(field: &str) -> PendingInputData {
    let mut value = input();
    value.requests = vec![types::ElicitationRequest {
        id: "question".to_owned(),
        message: "Confirm".to_owned(),
        input: types::ElicitationInput::Form(r#"{"type":"object"}"#.to_owned()),
    }];
    let capacity = 512 * 1024;
    match field {
        "server" => value.operation.server = ServerIdentity::new(reserved_metadata(capacity, "docs")),
        "request id" => value.requests[0].id = reserved_metadata(capacity, "question"),
        "message" => value.requests[0].message = reserved_metadata(capacity, "Confirm"),
        "form" => {
            value.requests[0].input = types::ElicitationInput::Form(reserved_metadata(capacity, r#"{"type":"object"}"#))
        }
        "url" => {
            value.requests[0].input =
                types::ElicitationInput::Url(reserved_metadata(capacity, "https://example.test/confirm"))
        }
        "request storage" => {
            value.requests = Vec::with_capacity(capacity.div_ceil(std::mem::size_of::<types::ElicitationRequest>()))
        }
        _ => panic!("unknown metadata field"),
    }
    value
}

#[tokio::test]
async fn pending_metadata_counts_every_retained_capacity_and_cancels_refused_input() {
    for field in ["server", "request id", "message", "form", "url", "request storage"] {
        let (mut store, mut owner) = fixture();
        let broker = open(&mut store).await.expect("broker").rep();
        let (stream, events) = feature(&mut store, &mut owner, broker).await;
        let cancellation = events.cancellation();
        let (send, mut receiver) = unbounded_channel();
        stream.pipe(&mut store, Forward(send)).expect("pipe operation");
        let mut retained = Vec::new();
        for _ in 0..15 {
            assert!(
                events
                    .try_send(Ok(OwnerOperationEvent::InputRequired(pending_metadata_field(field))))
                    .is_ok()
            );
            let Ok(client::OperationEvent::InputRequired(handle)) = receive(&mut store, &mut receiver).await else {
                panic!("{field} within metadata capacity");
            };
            retained.push(handle);
        }
        let next = store.data().mcp_resources.next;
        assert!(
            events
                .try_send(Ok(OwnerOperationEvent::InputRequired(pending_metadata_field(field))))
                .is_ok()
        );
        assert!(
            matches!(
                receive(&mut store, &mut receiver).await,
                Err(client::BrokerError::Overflow)
            ),
            "{field} capacity must count"
        );
        assert!(cancellation.is_cancelled(), "{field}");
        assert_eq!(store.data().mcp_resources.pending.len(), 15, "{field}");
        assert_eq!(store.data().mcp_resources.next, next, "{field}");
        assert!(
            matches!(
                events.try_send(Ok(OwnerOperationEvent::UrlCompletion)),
                Err(DeliveryError::Cancelled(_))
            ),
            "{field}"
        );
    }
}

fn cross_field_pending_metadata() -> PendingInputData {
    let mut value = input();
    let capacity = 128 * 1024;
    value.operation.server = ServerIdentity::new(reserved_metadata(capacity, "docs"));
    value.requests = vec![types::ElicitationRequest {
        id: reserved_metadata(capacity, "question"),
        message: reserved_metadata(capacity, "Confirm"),
        input: types::ElicitationInput::Form(reserved_metadata(capacity, r#"{"type":"object"}"#)),
    }];
    value
}

#[tokio::test]
async fn pending_metadata_is_shared_and_cancel_or_drop_restores_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.expect("broker").rep();
    let (stream, events) = feature(&mut store, &mut owner, broker).await;
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).expect("pipe operation");
    let mut handles = Vec::new();
    for _ in 0..15 {
        assert!(
            events
                .try_send(Ok(OwnerOperationEvent::InputRequired(cross_field_pending_metadata())))
                .is_ok()
        );
        let Ok(client::OperationEvent::InputRequired(handle)) = receive(&mut store, &mut receiver).await else {
            panic!("admitted input")
        };
        handles.push(handle);
    }
    let (other, other_events) = feature(&mut store, &mut owner, broker).await;
    let cancelled = other_events.cancellation();
    let (send, mut other_receiver) = unbounded_channel();
    other.pipe(&mut store, Forward(send)).expect("pipe other operation");
    let next = store.data().mcp_resources.next;
    assert!(
        other_events
            .try_send(Ok(OwnerOperationEvent::InputRequired(cross_field_pending_metadata())))
            .is_ok()
    );
    assert!(matches!(
        receive(&mut store, &mut other_receiver).await,
        Err(client::BrokerError::Overflow)
    ));
    assert!(cancelled.is_cancelled());
    assert_eq!(store.data().mcp_resources.pending.len(), 15);
    assert_eq!(store.data().mcp_resources.next, next);
    <HostState as client::HostPendingInput>::cancel(store.data_mut(), handles.remove(0));
    let (replacement, replacement_events) = feature(&mut store, &mut owner, broker).await;
    let (send, mut replacement_receiver) = unbounded_channel();
    replacement.pipe(&mut store, Forward(send)).expect("pipe replacement");
    assert!(
        replacement_events
            .try_send(Ok(OwnerOperationEvent::InputRequired(cross_field_pending_metadata())))
            .is_ok()
    );
    let Ok(client::OperationEvent::InputRequired(replacement_handle)) =
        receive(&mut store, &mut replacement_receiver).await
    else {
        panic!("cancel restores capacity")
    };
    assert_eq!(store.data().mcp_resources.pending.len(), 15);
    <HostState as client::HostPendingInput>::drop(store.data_mut(), replacement_handle).expect("drop input");
    assert!(
        replacement_events
            .try_send(Ok(OwnerOperationEvent::InputRequired(cross_field_pending_metadata())))
            .is_ok()
    );
    assert!(matches!(
        receive(&mut store, &mut replacement_receiver).await,
        Ok(client::OperationEvent::InputRequired(_))
    ));
    assert_eq!(store.data().mcp_resources.pending.len(), 15);
}
