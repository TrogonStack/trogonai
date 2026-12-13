//! Send-safe MCP owner boundary and lifecycle regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;

use trogonai_harness_wasmtime_host::mcp_broker::{
    BrokerReply, BrokerRequest, McpBrokerHandle, OwnerChangeEvent, OwnerOperationEvent, PendingInputData, SelectionId,
};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::client;
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::types;
use trogonai_harness_wasmtime_host::mcp_events::DeliveryError;
use trogonai_harness_wasmtime_host::mcp_events::{BrokerEpoch, OperationIdentity, RequestIdentity, ServerIdentity};

fn capacity(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("test capacity is non-zero")
}

fn operation() -> OperationIdentity {
    OperationIdentity {
        server: ServerIdentity::new("docs"),
        request: RequestIdentity::new(7),
    }
}

fn epoch() -> BrokerEpoch {
    BrokerEpoch {
        runtime: 1,
        connection: 2,
        client: 3,
        catalog: 4,
        request: 5,
        authentication: 6,
    }
}

#[test]
fn wasmtime_holds_only_a_send_safe_broker_handle() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<McpBrokerHandle>();
}

#[tokio::test]
async fn a_missing_native_owner_is_explicitly_unavailable() {
    let (broker, owner) = McpBrokerHandle::channel(capacity(1), capacity(1));
    drop(owner);

    assert!(matches!(
        broker.request(BrokerRequest::Configured).await,
        Err(client::BrokerError::Unavailable)
    ));
}

#[tokio::test]
async fn configured_discovery_round_trips_through_the_native_owner() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(4));

    let client = broker.request(BrokerRequest::Configured);
    let native = async move {
        let command = owner.recv().await.expect("configured command");
        assert!(matches!(command.request(), BrokerRequest::Configured));
        command.respond(Ok(BrokerReply::Configured(Vec::new())));
    };
    let (reply, ()) = tokio::join!(client, native);

    assert!(matches!(reply, Ok(BrokerReply::Configured(servers)) if servers.is_empty()));
}

#[tokio::test]
async fn call_events_remain_ordered_and_stream_drop_cancels_the_owner_operation() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(4));

    let client = async move {
        let mut stream = broker
            .call(
                SelectionId::new(3),
                operation(),
                "{}".to_owned(),
                client::CallMeta {
                    traceparent: Some("00-0102030405060708090a0b0c0d0e0f10-0000000000000007-01".to_owned()),
                    idempotency_key: Some("key-7".to_owned()),
                },
            )
            .await
            .expect("owner accepted call");
        let first = stream.recv().await.expect("progress event");
        let second = stream.recv().await.expect("input-required event");
        let third = stream.recv().await.expect("URL completion event");
        assert_eq!(first.sequence.get(), 0);
        assert_eq!(second.sequence.get(), 1);
        assert_eq!(third.sequence.get(), 2);
        assert!(matches!(first.value, Ok(OwnerOperationEvent::Progress(_))));
        assert!(matches!(
            second.value,
            Ok(OwnerOperationEvent::InputRequired(PendingInputData {
                epoch: captured,
                ..
            })) if captured == epoch()
        ));
        assert!(matches!(third.value, Ok(OwnerOperationEvent::UrlCompletion)));
        drop(stream);
    };
    let native = async move {
        let command = owner.recv().await.expect("call command");
        let (request, reply) = command.into_parts();
        let BrokerRequest::Call {
            selection,
            operation: called_operation,
            arguments_json,
            meta,
            events,
        } = request
        else {
            panic!("expected call command");
        };
        assert_eq!(
            meta.traceparent.as_deref(),
            Some("00-0102030405060708090a0b0c0d0e0f10-0000000000000007-01")
        );
        assert_eq!(meta.idempotency_key.as_deref(), Some("key-7"));
        assert_eq!(selection, SelectionId::new(3));
        assert_eq!(called_operation, operation());
        assert_eq!(arguments_json, "{}");
        let cancellation = events.cancellation();
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        assert!(events
            .try_send(Ok(OwnerOperationEvent::Progress(
                trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::types::ProgressEvent {
                    token: "request-7".to_owned(),
                    progress: 1.0,
                    total: Some(2.0),
                    message: Some("working".to_owned()),
                },
            )))
            .is_ok());
        assert!(
            events
                .try_send(Ok(OwnerOperationEvent::InputRequired(PendingInputData {
                    operation: operation(),
                    epoch: epoch(),
                    requests: Vec::new(),
                })))
                .is_ok()
        );
        assert!(events.try_send(Ok(OwnerOperationEvent::UrlCompletion)).is_ok());
        cancellation.cancelled().await;
    };

    tokio::join!(client, native);
}

#[tokio::test]
async fn watch_events_are_host_sequenced_and_disconnect_cancels_the_subscription() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(2));

    let client = async move {
        let mut stream = broker
            .watch(
                client::ServerId {
                    value: "docs".to_owned(),
                },
                client::WatchFilter {
                    catalogs: vec![client::CatalogKind::Tools],
                    resource_uris: Vec::new(),
                },
            )
            .await
            .expect("owner accepted watch");
        let event = stream.recv().await.expect("catalog event");
        assert_eq!(event.sequence.get(), 0);
        assert!(matches!(
            event.value,
            Ok(OwnerChangeEvent {
                value: client::Change::Catalog(client::CatalogKind::Tools),
                ..
            })
        ));
        drop(stream);
    };
    let native = async move {
        let command = owner.recv().await.expect("watch command");
        let (request, reply) = command.into_parts();
        let BrokerRequest::Watch { events, .. } = request else {
            panic!("expected watch command");
        };
        let cancellation = events.cancellation();
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        assert!(
            events
                .try_send(Ok(OwnerChangeEvent {
                    server: client::ServerId {
                        value: "docs".to_owned(),
                    },
                    connection_generation: 2,
                    catalog_generation: 3,
                    auth_generation: 4,
                    value: client::Change::Catalog(client::CatalogKind::Tools),
                }))
                .is_ok()
        );
        cancellation.cancelled().await;
    };

    tokio::join!(client, native);
}

#[test]
fn pending_input_carries_every_epoch_for_owner_side_stale_answer_rejection() {
    let pending = trogonai_harness_wasmtime_host::mcp_broker::PendingInputData {
        operation: operation(),
        epoch: epoch(),
        requests: Vec::new(),
    };

    assert_eq!(pending.operation, operation());
    assert_eq!(pending.epoch.authentication, 6);
}

async fn byte_budget_call(
    broker: &McpBrokerHandle,
    owner: &mut trogonai_harness_wasmtime_host::mcp_broker::McpBrokerOwner,
) -> (
    trogonai_harness_wasmtime_host::mcp_broker::OperationStream,
    trogonai_harness_wasmtime_host::mcp_events::EventSink<Result<OwnerOperationEvent, client::BrokerError>>,
) {
    let request = broker.call(
        SelectionId::new(3),
        operation(),
        "{}".to_owned(),
        client::CallMeta {
            traceparent: None,
            idempotency_key: None,
        },
    );
    let reply = async {
        let (request, reply) = owner.recv().await.expect("call command").into_parts();
        let BrokerRequest::Call { events, .. } = request else {
            panic!("call command");
        };
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        events
    };
    let (stream, events) = tokio::join!(request, reply);
    (stream.expect("call accepted"), events)
}

async fn byte_budget_feature(
    broker: &McpBrokerHandle,
    owner: &mut trogonai_harness_wasmtime_host::mcp_broker::McpBrokerOwner,
) -> (
    trogonai_harness_wasmtime_host::mcp_broker::OperationStream,
    trogonai_harness_wasmtime_host::mcp_events::EventSink<Result<OwnerOperationEvent, client::BrokerError>>,
) {
    let request = broker.feature(
        client::ServerId {
            value: "docs".to_owned(),
        },
        client::FeatureRequest::ListResources(None),
        operation(),
    );
    let reply = async {
        let (request, reply) = owner.recv().await.expect("feature command").into_parts();
        let BrokerRequest::Feature { events, .. } = request else {
            panic!("feature command");
        };
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        events
    };
    let (stream, events) = tokio::join!(request, reply);
    (stream.expect("feature accepted"), events)
}

async fn byte_budget_watch(
    broker: &McpBrokerHandle,
    owner: &mut trogonai_harness_wasmtime_host::mcp_broker::McpBrokerOwner,
) -> (
    trogonai_harness_wasmtime_host::mcp_broker::ChangeStream,
    trogonai_harness_wasmtime_host::mcp_events::EventSink<Result<OwnerChangeEvent, client::BrokerError>>,
) {
    let request = broker.watch(
        client::ServerId {
            value: "docs".to_owned(),
        },
        client::WatchFilter {
            catalogs: Vec::new(),
            resource_uris: Vec::new(),
        },
    );
    let reply = async {
        let (request, reply) = owner.recv().await.expect("watch command").into_parts();
        let BrokerRequest::Watch { events, .. } = request else {
            panic!("watch command");
        };
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        events
    };
    let (stream, events) = tokio::join!(request, reply);
    (stream.expect("watch accepted"), events)
}

fn retained_progress(bytes: usize) -> Result<OwnerOperationEvent, client::BrokerError> {
    Ok(OwnerOperationEvent::Progress(
        trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::types::ProgressEvent {
            token: "request-7".to_owned(),
            progress: 1.0,
            total: None,
            message: Some("x".repeat(bytes)),
        },
    ))
}

fn retained_change(bytes: usize) -> Result<OwnerChangeEvent, client::BrokerError> {
    Ok(OwnerChangeEvent {
        server: client::ServerId {
            value: "docs".to_owned(),
        },
        connection_generation: 1,
        catalog_generation: 1,
        auth_generation: 1,
        value: client::Change::ResourceUpdated("u".repeat(bytes)),
    })
}

#[tokio::test]
async fn oversized_event_preserves_payload_and_does_not_consume_sequence_or_cancel() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(4));
    let (mut stream, events) = byte_budget_call(&broker, &mut owner).await;
    let bytes = 16 * 1024 * 1024 + 1;
    let Err(DeliveryError::Overflow(Ok(OwnerOperationEvent::Progress(progress)))) =
        events.try_send(retained_progress(bytes))
    else {
        panic!("single oversized event must return the original payload");
    };
    assert_eq!(progress.message.as_ref().expect("message").len(), bytes);
    assert!(!events.cancellation().is_cancelled());
    assert_eq!(
        events
            .try_send(Ok(OwnerOperationEvent::EngineRequest(9)))
            .unwrap_or_else(|_| panic!("small event after refusal"))
            .get(),
        0
    );
    let next = stream.recv().await.expect("small event");
    assert_eq!(next.sequence.get(), 0);
    assert!(matches!(next.value, Ok(OwnerOperationEvent::EngineRequest(9))));
}

#[tokio::test]
async fn call_feature_watch_and_clones_share_bytes_recovered_by_reads_and_drops() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(4), capacity(32));
    let cloned = broker.clone();
    let (mut calls, call_events) = byte_budget_call(&broker, &mut owner).await;
    let (watches, watch_events) = byte_budget_watch(&cloned, &mut owner).await;
    let bytes = 7 * 1024 * 1024;
    for expected in 0..8 {
        assert_eq!(
            call_events
                .try_send(retained_progress(bytes))
                .unwrap_or_else(|_| panic!("within shared budget"))
                .get(),
            expected
        );
    }
    assert_eq!(
        watch_events
            .try_send(retained_change(bytes))
            .unwrap_or_else(|_| panic!("last shared capacity"))
            .get(),
        0
    );
    assert!(matches!(
        watch_events.try_send(retained_change(bytes)),
        Err(DeliveryError::Overflow(_))
    ));
    assert!(!call_events.cancellation().is_cancelled());
    assert!(!watch_events.cancellation().is_cancelled());
    let first = calls.recv().await.expect("oldest call retained");
    assert_eq!(first.sequence.get(), 0);
    assert!(matches!(first.value, Ok(OwnerOperationEvent::Progress(ref progress))
        if progress.message.as_ref().is_some_and(|message| message.len() == bytes)));
    assert_eq!(
        watch_events
            .try_send(retained_change(bytes))
            .unwrap_or_else(|_| panic!("read restores shared bytes"))
            .get(),
        1
    );
    drop(first);
    drop(calls);
    assert!(call_events.cancellation().is_cancelled());
    assert!(!watch_events.cancellation().is_cancelled());
    let (_features, feature_events) = byte_budget_feature(&broker, &mut owner).await;
    for expected in 0..7 {
        assert_eq!(
            feature_events
                .try_send(retained_progress(bytes))
                .unwrap_or_else(|_| panic!("call drop restores bytes"))
                .get(),
            expected
        );
    }
    assert!(matches!(
        feature_events.try_send(retained_progress(bytes)),
        Err(DeliveryError::Overflow(_))
    ));
    drop(watches);
    assert!(watch_events.cancellation().is_cancelled());
    for expected in 7..9 {
        assert_eq!(
            feature_events
                .try_send(retained_progress(bytes))
                .unwrap_or_else(|_| panic!("watch drop restores bytes"))
                .get(),
            expected
        );
    }
    assert!(matches!(
        feature_events.try_send(retained_progress(bytes)),
        Err(DeliveryError::Overflow(_))
    ));
}

fn oversized_capacity_response(case: usize) -> client::Response {
    let oversized = || String::with_capacity(16 * 1024 * 1024 + 1);
    match case {
        0 => client::Response::Tool(types::ToolCallResult {
            status: types::CallStatus::Success,
            content: Vec::new(),
            structured_json: Some(oversized()),
            metadata_json: None,
            is_error: false,
        }),
        1 => client::Response::Resources(types::ResourcePage {
            items: vec![types::ResourceDescriptor {
                uri: String::new(),
                name: String::new(),
                title: None,
                description: None,
                mime_type: None,
                size: None,
                icons_json: None,
                annotations_json: None,
                metadata_json: Some(oversized()),
            }],
            next_cursor: None,
        }),
        2 => client::Response::Templates(types::TemplatePage {
            items: vec![types::ResourceTemplate {
                uri_template: oversized(),
                name: String::new(),
                title: None,
                description: None,
                mime_type: None,
                icons_json: None,
                annotations_json: None,
                metadata_json: None,
            }],
            next_cursor: None,
        }),
        3 => client::Response::ResourceContents(vec![types::ResourceContent {
            uri: String::new(),
            mime_type: None,
            annotations_json: None,
            metadata_json: None,
            data: types::ResourceData::Blob(Vec::with_capacity(16 * 1024 * 1024 + 1)),
        }]),
        4 => client::Response::Prompts(types::PromptPage {
            prompts: vec![types::Prompt {
                name: String::new(),
                title: None,
                description: None,
                arguments: vec![types::PromptArgument {
                    name: String::new(),
                    description: Some(oversized()),
                    required: false,
                }],
                icons_json: None,
                metadata_json: None,
            }],
            next_cursor: None,
        }),
        5 => client::Response::Prompt(types::PromptResult {
            description: None,
            messages: vec![types::PromptMessage {
                role: types::Role::Assistant,
                content: vec![types::Content {
                    value: types::ContentValue::Image(types::BinaryContent {
                        media_type: String::new(),
                        data: Vec::with_capacity(16 * 1024 * 1024 + 1),
                    }),
                    annotations_json: None,
                    metadata_json: None,
                }],
            }],
        }),
        6 => client::Response::Completion(types::CompleteResult {
            values: vec![oversized()],
            total: None,
            has_more: false,
        }),
        _ => unreachable!("closed response cases"),
    }
}

#[tokio::test]
async fn every_terminal_response_rejects_oversized_nested_retained_capacity() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(16));
    let (_stream, events) = byte_budget_feature(&broker, &mut owner).await;
    for case in 0..7 {
        assert!(
            matches!(
                events.try_send(Ok(OwnerOperationEvent::Completed(oversized_capacity_response(case)))),
                Err(DeliveryError::Overflow(Ok(OwnerOperationEvent::Completed(_))))
            ),
            "response case {case}"
        );
    }
    assert_eq!(
        events
            .try_send(Ok(OwnerOperationEvent::UrlCompletion))
            .unwrap_or_else(|_| panic!("no leaked bytes or positions"))
            .get(),
        0
    );
}

#[tokio::test]
async fn reserved_empty_vector_and_protocol_error_capacity_are_not_free() {
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(2), capacity(4));
    let (_stream, events) = byte_budget_call(&broker, &mut owner).await;
    let items = (16 * 1024 * 1024) / std::mem::size_of::<types::Content>() + 1;
    let response = client::Response::Tool(types::ToolCallResult {
        status: types::CallStatus::Success,
        content: Vec::with_capacity(items),
        structured_json: None,
        metadata_json: None,
        is_error: false,
    });
    assert!(matches!(
        events.try_send(Ok(OwnerOperationEvent::Completed(response))),
        Err(DeliveryError::Overflow(_))
    ));
    let error = client::BrokerError::Protocol(types::McpError::Failed(String::with_capacity(16 * 1024 * 1024 + 1)));
    assert!(matches!(
        events.try_send(Err(error)),
        Err(DeliveryError::Overflow(Err(client::BrokerError::Protocol(
            types::McpError::Failed(_)
        ))))
    ));
    assert_eq!(
        events
            .try_send(Ok(OwnerOperationEvent::EngineRequest(11)))
            .unwrap_or_else(|_| panic!("refusal did not consume credit"))
            .get(),
        0
    );
}
