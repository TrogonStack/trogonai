use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::FutureExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use wasmtime::component::{HasSelf, Lift, Resource, Source, StreamConsumer, StreamReader, StreamResult};
use wasmtime::{Store, StoreContextMut};

use super::admission_tests::{fixture, input, open, select};
use super::{HostState, OwnerOperationEvent, client};
use crate::mcp_broker::{BrokerReply, BrokerRequest, McpBrokerHandle, McpBrokerOwner, OwnerChangeEvent};
use crate::mcp_events::{EventSink, OperationIdentity};

type OperationItem = Result<client::OperationEvent, client::BrokerError>;
type ChangeItem = Result<client::ChangeEvent, client::BrokerError>;
type OperationSink = EventSink<Result<OwnerOperationEvent, client::BrokerError>>;
type ChangeSink = EventSink<Result<OwnerChangeEvent, client::BrokerError>>;

async fn operation(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
    selected: Option<u32>,
    response: Result<BrokerReply, client::BrokerError>,
) -> (
    Result<StreamReader<OperationItem>, client::BrokerError>,
    Option<(OperationSink, OperationIdentity)>,
) {
    let call = store.run_concurrent(async |accessor| {
        if let Some(selected) = selected {
            <HasSelf<HostState> as client::HostSelectedToolWithStore<HostState>>::call(
                accessor,
                Resource::new_borrow(selected),
                "{}".to_owned(),
                client::CallMeta {
                    traceparent: None,
                    idempotency_key: None,
                },
            )
            .await
        } else {
            <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::feature(
                accessor,
                Resource::new_borrow(broker),
                client::ServerId {
                    value: "docs".to_owned(),
                },
                client::FeatureRequest::ListResources(None),
            )
            .await
        }
    });
    tokio::pin!(call);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            biased;
            result = &mut call => (result.expect("host execution"), None),
            command = owner.recv() => {
                let (request, reply) = command.expect("operation command").into_parts();
                let (events, identity) = match request {
                    BrokerRequest::Feature { events, operation, .. } if selected.is_none() => (events, operation),
                    BrokerRequest::Call { events, operation, .. } if selected.is_some() => (events, operation),
                    _ => panic!("unexpected owner command"),
                };
                assert!(reply.send(response).is_ok());
                (call.await.expect("host execution"), Some((events, identity)))
            }
        }
    })
    .await
    .expect("operation admission settles")
}

async fn watch(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
    response: Result<BrokerReply, client::BrokerError>,
) -> (
    Result<StreamReader<ChangeItem>, client::BrokerError>,
    Option<ChangeSink>,
) {
    let call = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::watch(
            accessor,
            Resource::new_borrow(broker),
            client::ServerId {
                value: "docs".to_owned(),
            },
            client::WatchFilter {
                catalogs: vec![client::CatalogKind::Tools],
                resource_uris: Vec::new(),
            },
        )
        .await
    });
    tokio::pin!(call);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            biased;
            result = &mut call => (result.expect("host execution"), None),
            command = owner.recv() => {
                let (request, reply) = command.expect("watch command").into_parts();
                let BrokerRequest::Watch { events, .. } = request else { panic!("unexpected owner command"); };
                assert!(reply.send(response).is_ok());
                (call.await.expect("host execution"), Some(events))
            }
        }
    })
    .await
    .expect("subscription admission settles")
}

async fn accepted_operation(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
) -> (StreamReader<OperationItem>, OperationSink) {
    let (result, delivered) = operation(store, owner, broker, None, Ok(BrokerReply::Accepted)).await;
    (
        result.expect("operation admitted"),
        delivered.expect("owner dispatch").0,
    )
}

async fn accepted_watch(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
) -> (StreamReader<ChangeItem>, ChangeSink) {
    let (result, delivered) = watch(store, owner, broker, Ok(BrokerReply::Accepted)).await;
    (
        result.expect("subscription admitted"),
        delivered.expect("owner dispatch"),
    )
}

async fn unpolled_start_reserves_capacity(
    store: &mut Store<HostState>,
    owner: &mut McpBrokerOwner,
    broker: u32,
    subscription: bool,
) {
    let call = store.run_concurrent(async |accessor| {
        let server = || client::ServerId {
            value: "docs".to_owned(),
        };
        if subscription {
            let filter = || client::WatchFilter {
                catalogs: vec![client::CatalogKind::Tools],
                resource_uris: Vec::new(),
            };
            let pending = <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::watch(
                accessor,
                Resource::new_borrow(broker),
                server(),
                filter(),
            );
            let result = <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::watch(
                accessor,
                Resource::new_borrow(broker),
                server(),
                filter(),
            )
            .await;
            drop(pending);
            assert!(matches!(result, Err(client::BrokerError::Overflow)));
        } else {
            let pending = <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::feature(
                accessor,
                Resource::new_borrow(broker),
                server(),
                client::FeatureRequest::ListResources(None),
            );
            let result = <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::feature(
                accessor,
                Resource::new_borrow(broker),
                server(),
                client::FeatureRequest::ListResources(None),
            )
            .await;
            drop(pending);
            assert!(matches!(result, Err(client::BrokerError::Overflow)));
        }
    });
    tokio::pin!(call);
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            biased;
            result = &mut call => result.expect("host execution"),
            command = owner.recv() => {
                let command = command.expect("unexpected excess dispatch");
                command.respond(Ok(BrokerReply::Accepted));
                call.await.expect("host execution");
            }
        }
    })
    .await
    .expect("unpolled admission settles");
    assert!(owner.recv().now_or_never().is_none());
}

struct Forward<T>(UnboundedSender<T>);

impl<T: Lift + Send + 'static> StreamConsumer<HostState> for Forward<T> {
    type Item = T;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, T>,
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

async fn closed<T: Send + 'static>(store: &mut Store<HostState>, receiver: &mut UnboundedReceiver<T>) {
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        store.run_concurrent(async |_| receiver.recv().await),
    )
    .await
    .expect("producer closes its consumer")
    .expect("host execution");
    assert!(result.is_none(), "closed producer must not invent an event");
}

#[tokio::test]
async fn operation_ceiling_is_shared_by_calls_features_and_brokers_but_not_stores() {
    let (handle, mut owner) = McpBrokerHandle::channel(NonZeroUsize::new(4).unwrap(), NonZeroUsize::new(256).unwrap());
    let engine = crate::engine().unwrap();
    let mut store = crate::store(&engine, HostState::default().with_mcp_broker(handle.clone()));
    let mut other = crate::store(&engine, HostState::default().with_mcp_broker(handle));
    let first = open(&mut store).await.unwrap().rep();
    let second = open(&mut store).await.unwrap().rep();
    let selection = select(&mut store, &mut owner, first).await.unwrap().unwrap().rep();
    let mut retained = Vec::new();
    let mut identities = std::collections::HashSet::new();
    for index in 0..64 {
        let selected = (index % 2 == 1).then_some(selection);
        let (result, delivered) = operation(&mut store, &mut owner, first, selected, Ok(BrokerReply::Accepted)).await;
        let (events, identity) = delivered.unwrap();
        assert!(identities.insert(identity));
        retained.push((result.unwrap(), events));
    }
    for selected in [None, Some(selection)] {
        let (result, delivered) = operation(&mut store, &mut owner, second, selected, Ok(BrokerReply::Accepted)).await;
        assert!(matches!(result, Err(client::BrokerError::Overflow)));
        assert!(delivered.is_none());
        assert!(owner.recv().now_or_never().is_none());
    }
    let (bad, delivered) = operation(&mut store, &mut owner, u32::MAX, None, Ok(BrokerReply::Accepted)).await;
    assert!(matches!(bad, Err(client::BrokerError::Conflict)));
    assert!(delivered.is_none());
    assert!(retained.iter().all(|(_, events)| !events.cancellation().is_cancelled()));
    let mut subscription = accepted_watch(&mut store, &mut owner, second).await;
    subscription.0.close(&mut store).unwrap();
    let other_broker = open(&mut other).await.unwrap().rep();
    let mut separate = accepted_operation(&mut other, &mut owner, other_broker).await;
    separate.0.close(&mut other).unwrap();
    let (mut released, events) = retained.remove(0);
    released.close(&mut store).unwrap();
    assert!(events.cancellation().is_cancelled());
    let mut replacement = accepted_operation(&mut store, &mut owner, second).await;
    replacement.0.close(&mut store).unwrap();
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}

#[tokio::test]
async fn subscription_ceiling_is_shared_across_brokers_and_recovers_after_reader_close() {
    let (mut store, mut owner) = fixture();
    let first = open(&mut store).await.unwrap().rep();
    let second = open(&mut store).await.unwrap().rep();
    let mut retained = Vec::new();
    for _ in 0..32 {
        retained.push(accepted_watch(&mut store, &mut owner, first).await);
    }
    let (result, delivered) = watch(&mut store, &mut owner, second, Ok(BrokerReply::Accepted)).await;
    assert!(matches!(result, Err(client::BrokerError::Overflow)));
    assert!(delivered.is_none());
    assert!(owner.recv().now_or_never().is_none());
    let (bad, delivered) = watch(&mut store, &mut owner, u32::MAX, Ok(BrokerReply::Accepted)).await;
    assert!(matches!(bad, Err(client::BrokerError::Conflict)));
    assert!(delivered.is_none());
    assert!(retained.iter().all(|(_, events)| !events.cancellation().is_cancelled()));
    let mut operation = accepted_operation(&mut store, &mut owner, first).await;
    operation.0.close(&mut store).unwrap();
    let (mut released, events) = retained.remove(0);
    released.close(&mut store).unwrap();
    assert!(events.cancellation().is_cancelled());
    let mut replacement = accepted_watch(&mut store, &mut owner, second).await;
    replacement.0.close(&mut store).unwrap();
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}

#[tokio::test]
async fn operation_eof_and_observed_owner_cancellation_release_stream_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.unwrap().rep();
    let mut retained = Vec::new();
    for _ in 0..64 {
        retained.push(accepted_operation(&mut store, &mut owner, broker).await);
    }
    let (stream, events) = retained.remove(0);
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).unwrap();
    drop(events);
    closed(&mut store, &mut receiver).await;
    retained.push(accepted_operation(&mut store, &mut owner, broker).await);
    let (stream, events) = retained.remove(0);
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).unwrap();
    assert!(events.try_send(Ok(OwnerOperationEvent::InputRequired(input()))).is_ok());
    events.cancellation().cancel();
    closed(&mut store, &mut receiver).await;
    retained.push(accepted_operation(&mut store, &mut owner, broker).await);
    assert!(retained.iter().all(|(_, events)| !events.cancellation().is_cancelled()));
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}

#[tokio::test]
async fn subscription_eof_and_observed_owner_cancellation_release_stream_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.unwrap().rep();
    let mut retained = Vec::new();
    for _ in 0..32 {
        retained.push(accepted_watch(&mut store, &mut owner, broker).await);
    }
    let (stream, events) = retained.remove(0);
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).unwrap();
    drop(events);
    closed(&mut store, &mut receiver).await;
    retained.push(accepted_watch(&mut store, &mut owner, broker).await);
    let (stream, events) = retained.remove(0);
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).unwrap();
    assert!(
        events
            .try_send(Ok(OwnerChangeEvent {
                server: client::ServerId {
                    value: "docs".to_owned(),
                },
                connection_generation: 1,
                catalog_generation: 1,
                auth_generation: 1,
                value: client::Change::Invalidated,
            }))
            .is_ok()
    );
    events.cancellation().cancel();
    closed(&mut store, &mut receiver).await;
    retained.push(accepted_watch(&mut store, &mut owner, broker).await);
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}

#[tokio::test]
async fn rejected_and_cancelled_operation_starts_do_not_consume_stream_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.unwrap().rep();
    let mut retained = Vec::new();
    for _ in 0..63 {
        retained.push(accepted_operation(&mut store, &mut owner, broker).await);
    }
    let (result, delivered) = operation(
        &mut store,
        &mut owner,
        broker,
        None,
        Err(client::BrokerError::Unavailable),
    )
    .await;
    assert!(matches!(result, Err(client::BrokerError::Unavailable)));
    assert!(delivered.unwrap().0.cancellation().is_cancelled());
    unpolled_start_reserves_capacity(&mut store, &mut owner, broker, false).await;
    let (events, reply) = {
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
        tokio::pin!(call);
        let command = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                biased;
                _ = &mut call => panic!("unanswered operation unexpectedly settled"),
                command = owner.recv() => command.expect("pending owner command"),
            }
        })
        .await
        .unwrap();
        let (request, reply) = command.into_parts();
        let BrokerRequest::Feature { events, .. } = request else {
            panic!("feature expected");
        };
        (events, reply)
    };
    assert!(events.cancellation().is_cancelled());
    assert!(reply.send(Ok(BrokerReply::Accepted)).is_err());
    retained.push(accepted_operation(&mut store, &mut owner, broker).await);
    let (result, delivered) = operation(&mut store, &mut owner, broker, None, Ok(BrokerReply::Accepted)).await;
    assert!(matches!(result, Err(client::BrokerError::Overflow)));
    assert!(delivered.is_none());
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}

#[tokio::test]
async fn rejected_and_cancelled_subscriptions_do_not_consume_stream_capacity() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.unwrap().rep();
    let mut retained = Vec::new();
    for _ in 0..31 {
        retained.push(accepted_watch(&mut store, &mut owner, broker).await);
    }
    let (result, delivered) = watch(&mut store, &mut owner, broker, Err(client::BrokerError::Unavailable)).await;
    assert!(matches!(result, Err(client::BrokerError::Unavailable)));
    assert!(delivered.unwrap().cancellation().is_cancelled());
    unpolled_start_reserves_capacity(&mut store, &mut owner, broker, true).await;
    let (events, reply) = {
        let call = store.run_concurrent(async |accessor| {
            <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::watch(
                accessor,
                Resource::new_borrow(broker),
                client::ServerId {
                    value: "docs".to_owned(),
                },
                client::WatchFilter {
                    catalogs: vec![client::CatalogKind::Tools],
                    resource_uris: Vec::new(),
                },
            )
            .await
        });
        tokio::pin!(call);
        let command = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                biased;
                _ = &mut call => panic!("unanswered watch unexpectedly settled"),
                command = owner.recv() => command.expect("pending owner command"),
            }
        })
        .await
        .unwrap();
        let (request, reply) = command.into_parts();
        let BrokerRequest::Watch { events, .. } = request else {
            panic!("watch expected");
        };
        (events, reply)
    };
    assert!(events.cancellation().is_cancelled());
    assert!(reply.send(Ok(BrokerReply::Accepted)).is_err());
    retained.push(accepted_watch(&mut store, &mut owner, broker).await);
    let (result, delivered) = watch(&mut store, &mut owner, broker, Ok(BrokerReply::Accepted)).await;
    assert!(matches!(result, Err(client::BrokerError::Overflow)));
    assert!(delivered.is_none());
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}

#[tokio::test]
async fn pending_input_refusal_releases_its_operation_slot_without_cancelling_other_streams() {
    let (mut store, mut owner) = fixture();
    let broker = open(&mut store).await.unwrap().rep();
    let mut retained = Vec::new();
    for _ in 0..64 {
        retained.push(accepted_operation(&mut store, &mut owner, broker).await);
    }
    let (stream, events) = retained.remove(0);
    let (send, mut receiver) = unbounded_channel();
    stream.pipe(&mut store, Forward(send)).unwrap();
    for _ in 0..128 {
        assert!(events.try_send(Ok(OwnerOperationEvent::InputRequired(input()))).is_ok());
    }
    let mut pending = Vec::new();
    for _ in 0..128 {
        let event = tokio::time::timeout(
            Duration::from_secs(5),
            store.run_concurrent(async |_| receiver.recv().await),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let Ok(client::OperationEvent::InputRequired(resource)) = event else {
            panic!("input required");
        };
        pending.push(resource);
    }
    assert!(events.try_send(Ok(OwnerOperationEvent::InputRequired(input()))).is_ok());
    let event = tokio::time::timeout(
        Duration::from_secs(5),
        store.run_concurrent(async |_| receiver.recv().await),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(matches!(event, Err(client::BrokerError::Overflow)));
    assert!(events.cancellation().is_cancelled());
    assert!(retained.iter().all(|(_, events)| !events.cancellation().is_cancelled()));
    let mut replacement = accepted_operation(&mut store, &mut owner, broker).await;
    replacement.0.close(&mut store).unwrap();
    for resource in pending {
        <HostState as client::HostPendingInput>::drop(store.data_mut(), resource).unwrap();
    }
    drop(store);
    assert!(retained.iter().all(|(_, events)| events.cancellation().is_cancelled()));
}
