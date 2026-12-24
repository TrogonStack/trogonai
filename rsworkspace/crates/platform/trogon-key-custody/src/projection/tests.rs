use super::*;
use crate::test_support::{binding_validation, tenant_configuration};
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_nats::test_support::JetStreamTestServer;

fn registered_event() -> KeyBackendEvent {
    KeyBackendEvent::from_event(pb::key_backend_event::Event::Registered(Box::new(
        pb::KeyBackendRegistered {
            key_backend_id: MessageField::some(pb::KeyBackendId {
                value: "backend-1".to_string(),
            }),
            configuration: MessageField::some(tenant_configuration("tenant-a")),
        },
    )))
}

fn bound_event() -> KeyBackendEvent {
    KeyBackendEvent::from_event(pb::key_backend_event::Event::ExternalKeyBound(Box::new(
        pb::ExternalKeyBound {
            key_backend_id: MessageField::some(pb::KeyBackendId {
                value: "backend-1".to_string(),
            }),
            key_ref: MessageField::some(pb::KeyRef {
                value: "key-ref-1".to_string(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: "purpose-1".to_string(),
            }),
            required_capabilities: vec![pb::KeyCapability::EnvelopeWrapping.into()],
            validation: MessageField::some(binding_validation()),
        },
    )))
}

fn observation(state: ProjectedKeyState, seconds: i64) -> ProjectedKeyStateObservation {
    ProjectedKeyStateObservation::new(state, ObservedAt::new(seconds, 0).expect("valid timestamp"))
}

async fn bound_projection() -> InMemoryProjection {
    let projection = InMemoryProjection::new();
    projection.apply(&registered_event()).await.expect("register");
    projection.apply(&bound_event()).await.expect("bind");
    projection
}

async fn projected_state(projection: &InMemoryProjection) -> ProjectedKeyState {
    projection
        .binding("key-ref-1")
        .await
        .expect("projection read")
        .expect("binding")
        .state
}

#[tokio::test]
async fn a_newer_veto_survives_projection_replay() {
    let projection = bound_projection().await;
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 1))
        .await
        .expect("active observation");
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
        .await
        .expect("veto observation");

    projection.apply(&bound_event()).await.expect("replay binding");

    assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);
}

#[tokio::test]
async fn a_stale_observation_cannot_re_enable_release() {
    let projection = bound_projection().await;
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
        .await
        .expect("veto observation");
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 1))
        .await
        .expect("stale observation");

    assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);
}

#[tokio::test]
async fn an_equal_timestamp_cannot_re_enable_release() {
    let projection = bound_projection().await;
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
        .await
        .expect("veto observation");
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 2))
        .await
        .expect("tied observation");
    assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);

    let projection = bound_projection().await;
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 2))
        .await
        .expect("active observation");
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
        .await
        .expect("tied veto");
    assert_eq!(projected_state(&projection).await, ProjectedKeyState::Disabled);
}

#[tokio::test]
async fn a_newer_observation_restores_release() {
    let projection = bound_projection().await;
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
        .await
        .expect("veto observation");
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 3))
        .await
        .expect("newer observation");

    assert_eq!(projected_state(&projection).await, ProjectedKeyState::Active);
}

#[tokio::test]
async fn observing_an_unbound_key_ref_is_refused() {
    let projection = InMemoryProjection::new();
    let error = projection
        .observe_key_state("missing", observation(ProjectedKeyState::Disabled, 1))
        .await
        .expect_err("missing binding");
    assert!(matches!(error, InMemoryProjectionError::MissingBinding(_)));
}

#[tokio::test]
async fn a_veto_survives_a_full_index_rebuild() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let index = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "OBSERVATION_INDEX".to_string(),
            ..Default::default()
        })
        .await
        .expect("index bucket");
    let observations = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "OBSERVATION_STATE".to_string(),
            ..Default::default()
        })
        .await
        .expect("observation bucket");
    let projection = KvProjection::with_observation_store(index, observations.clone());
    projection.apply(&registered_event()).await.expect("register");
    projection.apply(&bound_event()).await.expect("bind");
    projection
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Disabled, 2))
        .await
        .expect("veto observation");

    // Rebuild the index in a fresh bucket. Only the observation store
    // carries the veto across the rebuild.
    let rebuilt_index = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "OBSERVATION_INDEX_REBUILT".to_string(),
            ..Default::default()
        })
        .await
        .expect("rebuilt index bucket");
    let rebuilt = KvProjection::with_observation_store(rebuilt_index, observations);
    rebuilt.apply(&registered_event()).await.expect("register");
    rebuilt.apply(&bound_event()).await.expect("bind");
    assert_eq!(
        rebuilt
            .binding("key-ref-1")
            .await
            .expect("projection read")
            .expect("binding")
            .state,
        ProjectedKeyState::Disabled
    );

    rebuilt
        .observe_key_state("key-ref-1", observation(ProjectedKeyState::Active, 1))
        .await
        .expect("stale observation");
    assert_eq!(
        rebuilt
            .binding("key-ref-1")
            .await
            .expect("projection read")
            .expect("binding")
            .state,
        ProjectedKeyState::Disabled
    );
}

#[test]
fn wire_observations_reject_unspecified_state_and_invalid_time() {
    let valid = pb::KeyStateObservation {
        state: pb::KeyState::Disabled.into(),
        observed_at: MessageField::some(Timestamp {
            seconds: 1,
            nanos: 0,
            ..Default::default()
        }),
    };
    assert_eq!(
        ProjectedKeyStateObservation::from_proto(&valid),
        Some(observation(ProjectedKeyState::Disabled, 1))
    );

    let unspecified = pb::KeyStateObservation {
        state: pb::KeyState::Unspecified.into(),
        ..valid.clone()
    };
    assert_eq!(ProjectedKeyStateObservation::from_proto(&unspecified), None);

    let zero_time = pb::KeyStateObservation {
        observed_at: MessageField::some(Timestamp {
            seconds: 0,
            nanos: 0,
            ..Default::default()
        }),
        ..valid.clone()
    };
    assert_eq!(ProjectedKeyStateObservation::from_proto(&zero_time), None);

    let invalid_nanos = pb::KeyStateObservation {
        observed_at: MessageField::some(Timestamp {
            seconds: 1,
            nanos: 1_000_000_000,
            ..Default::default()
        }),
        ..valid
    };
    assert_eq!(ProjectedKeyStateObservation::from_proto(&invalid_nanos), None);
}
