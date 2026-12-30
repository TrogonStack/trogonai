use super::*;
use crate::peer::{PeerEnrolledError, PeerHistoryError, PeerJetStreamStore};

use trogon_peer::PeerHistory;

fn enrollment_event(peer: &PeerId, index: u128) -> Event {
    enrollment_for(peer, index, "alpha")
}

fn enrollment_for(peer: &PeerId, index: u128, name: &str) -> Event {
    let event = proto::PeerEvent {
        event: Some(
            proto::PeerEnrolled {
                enrollment: MessageField::some(proto::PeerEnrollment {
                    peer_id: Some(peer.as_str().to_owned()),
                    tenant_id: Some("tenant_alpha".to_owned()),
                    caller_id: Some(format!("caller_{name}")),
                    installation_id: Some(format!("installation_{name}")),
                    native_session_id: Some(format!("session_{name}")),
                    collaboration_ref: Some("collaboration_alpha".to_owned()),
                    display_name: Some("Review".to_owned()),
                    enrolled_at: MessageField::some(buffa_types::google::protobuf::Timestamp::from_unix(42, 0)),
                }),
            }
            .into(),
        ),
    };
    Event {
        id: EventId::from(Uuid::from_u128(index)),
        r#type: event.event_type().unwrap().to_owned(),
        content: EventEncode::encode(&event).unwrap(),
        headers: Headers::empty(),
    }
}

fn unknown_event(index: u128) -> Event {
    Event {
        id: EventId::from(Uuid::from_u128(index)),
        r#type: "trogonai.peers.v1alpha1.UnknownFact".to_owned(),
        content: vec![1, 2, 3],
        headers: Headers::empty(),
    }
}

#[tokio::test]
async fn protected_history_is_checked_on_open_and_on_later_reads() {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let config = config("tenant_alpha");
    let store = PeerJetStreamStore::open(js.clone(), &config)
        .await
        .expect("open protected peer store");
    let id = peer_id();
    assert!(
        !store
            .history(&id)
            .await
            .expect("empty history")
            .state()
            .enrollment
            .is_set()
    );

    let mut changed = js
        .get_stream(config.stream_name())
        .await
        .expect("stream")
        .get_info()
        .await
        .expect("info")
        .config;
    changed.max_messages_per_subject = 1;
    js.update_stream(changed).await.expect("weaken history");
    assert!(matches!(
        store
            .read_stream(ReadStreamRequest {
                stream_id: &id,
                from: ReadFrom::Beginning,
            })
            .await,
        Err(JetStreamStoreError::ResolveSubject(PeerSubjectError::UnsafeHistory(_)))
    ));
    assert!(matches!(
        PeerJetStreamStore::open(js, &config).await,
        Err(PeerStoreError::UnsafeConfig(
            PeerStreamConfigMismatchError::MaxMessagesPerSubject
        ))
    ));
}

#[tokio::test]
async fn history_returns_initial_state_and_rejects_unknown_or_misrouted_events() {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config("tenant_alpha");
    let store = PeerJetStreamStore::open(broker.jetstream().await, &config)
        .await
        .expect("open peer store");
    let id = peer_id();
    assert_eq!(
        store.history(&id).await.expect("empty").state().next_intake_ordinal,
        PeerHistory::initial().state().next_intake_ordinal
    );

    store
        .append_stream(AppendStreamRequest {
            stream_id: &id,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![enrollment_event(&id, 1)],
        })
        .await
        .expect("enroll peer");
    let history = store.history(&id).await.expect("enrolled history");
    assert_eq!(
        history
            .state()
            .enrollment
            .as_option()
            .and_then(|enrollment| enrollment.peer_id.as_deref()),
        Some(id.as_str())
    );

    let wrong = PeerId::parse("b".repeat(64)).unwrap();
    store
        .append_stream(AppendStreamRequest {
            stream_id: &wrong,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![enrollment_event(&id, 3)],
        })
        .await
        .expect("misrouted event");
    assert!(matches!(store.history(&wrong).await, Err(PeerHistoryError::Scope)));

    let other = PeerId::parse("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff").unwrap();
    store
        .append_stream(AppendStreamRequest {
            stream_id: &other,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![unknown_event(2)],
        })
        .await
        .expect("append unknown");
    assert!(matches!(
        store.history(&other).await,
        Err(PeerHistoryError::UnknownEvent) | Err(PeerHistoryError::Decode(_)) | Err(PeerHistoryError::Evolve(_))
    ));
}

#[tokio::test]
async fn enrolled_lists_deterministic_peer_ids_and_fails_closed_on_overflow() {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config("tenant_alpha");
    let store = PeerJetStreamStore::open(broker.jetstream().await, &config)
        .await
        .expect("open peer store");
    assert!(store.enrolled(8).await.expect("empty enrollment").is_empty());

    let first = EnrollmentIdentity::new(
        TrustedPeerOwner::new(
            TenantId::new("tenant_alpha").unwrap(),
            CallerId::new("caller_one").unwrap(),
        ),
        InstallationId::new("installation_one").unwrap(),
        NativeSessionId::new("session_one").unwrap(),
    )
    .peer_id()
    .clone();
    let second = EnrollmentIdentity::new(
        TrustedPeerOwner::new(
            TenantId::new("tenant_alpha").unwrap(),
            CallerId::new("caller_two").unwrap(),
        ),
        InstallationId::new("installation_two").unwrap(),
        NativeSessionId::new("session_two").unwrap(),
    )
    .peer_id()
    .clone();
    for (peer, index, name) in [(&first, 1u128, "one"), (&second, 2u128, "two")] {
        store
            .append_stream(AppendStreamRequest {
                stream_id: peer,
                stream_write_precondition: StreamWritePrecondition::NoStream,
                events: vec![enrollment_for(peer, index, name)],
            })
            .await
            .expect("append enrollment");
    }

    let store = PeerJetStreamStore::open(broker.jetstream().await, &config)
        .await
        .expect("reopen");
    assert!(
        store
            .history(&first)
            .await
            .expect("first history")
            .enrollment()
            .is_some()
    );
    // The second Peer shares the broker stream but has only its own enrollment.
    assert_eq!(store.history(&second).await.expect("second history").event_count(), 1);
    let listed = store.enrolled(8).await.expect("list enrolled");
    let mut expected = vec![first.clone(), second.clone()];
    expected.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    assert_eq!(listed, expected);
    assert!(matches!(store.enrolled(1).await, Err(PeerEnrolledError::Overflow)));
}
