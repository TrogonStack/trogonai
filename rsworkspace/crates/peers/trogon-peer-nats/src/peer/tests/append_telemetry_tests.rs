use buffa::MessageName as _;
use trogon_std::log_capture::{CapturedEvent, CapturedEvents, LevelFilter};

use super::*;
use crate::peer::PeerJetStreamStore;

const PRIVATE_MARKER: &str = "append-sensitive-marker";
const APPEND_CONFIRMED: &str = "peer event append confirmed";

fn typed_event(event_type: &str, index: u128, marker: &str) -> Event {
    Event {
        id: EventId::from(Uuid::from_u128(index)),
        r#type: event_type.to_owned(),
        content: marker.as_bytes().to_vec(),
        headers: Headers::from_entries([("secret", marker)]).unwrap(),
    }
}

fn confirmed(events: &CapturedEvents) -> Vec<CapturedEvent> {
    events
        .at(tracing::Level::INFO)
        .into_iter()
        .filter(|event| event.message() == Some(APPEND_CONFIRMED))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn successful_allowlisted_appends_record_only_stage_fields() {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = PeerJetStreamStore::open(broker.jetstream().await, &config("tenant_alpha"))
        .await
        .expect("open peer store");
    let id = peer_id();
    let captured = CapturedEvents::new();
    let _guard = captured.install(LevelFilter::INFO);

    store
        .append_stream(AppendStreamRequest {
            stream_id: &id,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![
                typed_event(proto::PeerMessageAccepted::FULL_NAME, 1, PRIVATE_MARKER),
                typed_event(proto::PeerMessageIntakeRecorded::FULL_NAME, 2, PRIVATE_MARKER),
                typed_event(proto::PeerBatchPrepared::FULL_NAME, 3, PRIVATE_MARKER),
                typed_event(proto::PeerBatchAcknowledged::FULL_NAME, 4, PRIVATE_MARKER),
                typed_event(proto::PeerMessageSettled::FULL_NAME, 5, PRIVATE_MARKER),
                typed_event(proto::PeerEnrolled::FULL_NAME, 6, PRIVATE_MARKER),
            ],
        })
        .await
        .expect("append allowlisted peer events");

    let confirmed = confirmed(&captured);
    assert_eq!(
        confirmed
            .iter()
            .map(|event| event.field("trogonai.peer.stage"))
            .collect::<Vec<_>>(),
        [
            Some("accepted"),
            Some("intake"),
            Some("prepared"),
            Some("application_acknowledged"),
            Some("settled"),
        ]
    );
    for event in &confirmed {
        assert_eq!(event.message(), Some(APPEND_CONFIRMED));
        assert!(
            event
                .field("trogonai.peer.stage")
                .is_some_and(|stage| !stage.contains(PRIVATE_MARKER))
        );
        assert!(!format!("{event:?}").contains(PRIVATE_MARKER));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unconfirmed_appends_emit_no_peer_stage_telemetry() {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let store = PeerJetStreamStore::open(broker.jetstream().await, &config("tenant_alpha"))
        .await
        .expect("open peer store");
    let id = peer_id();
    store
        .append_stream(AppendStreamRequest {
            stream_id: &id,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![typed_event(proto::PeerMessageAccepted::FULL_NAME, 1, PRIVATE_MARKER)],
        })
        .await
        .expect("seed stream");

    let captured = CapturedEvents::new();
    let _guard = captured.install(LevelFilter::INFO);
    let error = store
        .append_stream(AppendStreamRequest {
            stream_id: &id,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![typed_event(proto::PeerMessageSettled::FULL_NAME, 2, PRIVATE_MARKER)],
        })
        .await
        .expect_err("stale NoStream precondition must fail");

    assert!(matches!(error, JetStreamStoreError::OptimisticConcurrencyConflict(_)));
    assert!(confirmed(&captured).is_empty());
    assert!(
        captured
            .events()
            .iter()
            .all(|event| !format!("{event:?}").contains(PRIVATE_MARKER))
    );
}
