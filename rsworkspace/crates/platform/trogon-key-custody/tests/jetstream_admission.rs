#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::jetstream::kv;
use trogon_decider_nats::{JetStreamStore, ensure_bucket};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_key_custody::{
    AdmissionView, BindExternalKeyCommand, KEY_CUSTODY_EVENT_SUBJECT_PREFIX, KEY_CUSTODY_PROJECTION_BUCKET,
    KEY_CUSTODY_SNAPSHOT_BUCKET, KeyCustodyProjection, KeyCustodyRepository, KeyCustodySubjectResolver, KvProjection,
    ObservedAt, PauseKeyBackendCommand, ProjectedKeyState, ProjectedKeyStateObservation, RegisterKeyBackendCommand,
    RepositoryRegistrationReader, ValidateKeyBackendCommand, apply_events, ensure_key_custody_stream,
};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, KeyUseDenialReason,
    ResourceId, ResourceTypeId, TenantId, WrapDek, authorize_key_use,
};
use trogon_key_management_openbao::OpenBaoTransit;
use trogon_nats::test_support::JetStreamTestServer;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zeroize::Zeroizing;

use trogon_key_custody::test_support::{
    binding_validation, connected_validation, openbao_locator, tenant_configuration,
};

fn authenticated() -> AuthenticatedBinding {
    AuthenticatedBinding::new(
        TenantId::new("tenant-a").expect("tenant"),
        ResourceTypeId::new("resource-type").expect("resource type"),
        ResourceId::new("resource-1").expect("resource"),
        KeyPurpose::new("purpose-1").expect("purpose"),
        BindingVersion::new(1).expect("binding version"),
    )
}

#[tokio::test]
async fn protected_stream_and_projection_enforce_the_admission_lifecycle() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;

    let events_stream = ensure_key_custody_stream(&js).await.expect("protected stream");
    let config = &events_stream.cached_info().config;
    assert!(config.deny_delete);
    assert!(config.deny_purge);

    let snapshot_bucket = ensure_bucket(
        &js,
        kv::Config {
            bucket: KEY_CUSTODY_SNAPSHOT_BUCKET.to_string(),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .expect("snapshot bucket");
    let projection_bucket = ensure_bucket(
        &js,
        kv::Config {
            bucket: KEY_CUSTODY_PROJECTION_BUCKET.to_string(),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .expect("projection bucket");

    let store = JetStreamStore::builder(js, events_stream, snapshot_bucket)
        .with_subject_resolver(KeyCustodySubjectResolver::new(KEY_CUSTODY_EVENT_SUBJECT_PREFIX).expect("resolver"));
    let repository = KeyCustodyRepository::new(store.clone());
    let projection = KvProjection::new(projection_bucket);

    let register =
        RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("valid registration");
    let registered = repository.register(&register).await.expect("register");
    apply_events(&projection, registered.events())
        .await
        .expect("project registration");

    let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("valid validation");
    let validated = repository
        .execute(&validate, registered.stream_position())
        .await
        .expect("validate");
    apply_events(&projection, validated.events())
        .await
        .expect("project validation");

    let bind = BindExternalKeyCommand::new(
        "backend-1",
        "key-ref-1",
        "purpose-1",
        openbao_locator(),
        vec![trogonai_key_custody_proto::key_custody::v1alpha1::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("valid bind");
    let bound = repository
        .execute(&bind, validated.stream_position())
        .await
        .expect("bind");
    apply_events(&projection, bound.events())
        .await
        .expect("project binding");

    let view = AdmissionView::new(
        projection.clone(),
        RepositoryRegistrationReader::new(repository.clone()),
    );
    let key_ref = KeyRef::new("key-ref-1").expect("key ref");
    authorize_key_use(&view, &key_ref, &authenticated(), KeyUsage::Wrap)
        .await
        .expect("wrap admitted");

    let provider = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/transit/config/keys"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(r#"{"data":{"disable_upsert":true}}"#, "application/json"),
        )
        .expect(1)
        .mount(&provider)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/transit/encrypt/customer-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(r#"{"data":{"ciphertext":"vault:v1:fixture"}}"#, "application/json"),
        )
        .expect(1)
        .mount(&provider)
        .await;
    let mut transit = OpenBaoTransit::new(
        provider.uri().parse().expect("provider URL"),
        Zeroizing::new("fixture-only".into()),
        Duration::from_secs(3),
        view.clone(),
    )
    .expect("Transit adapter");
    transit.validate_mount("transit").await.expect("validated mount");
    transit
        .bind_key(key_ref.clone(), "transit".into(), "customer-key".into())
        .expect("bound locator");
    let wrapped = transit
        .wrap_dek(&key_ref, Dek::from_bytes(Zeroizing::new([0x7a; 32])), &authenticated())
        .await
        .expect("wrap reached Transit");
    assert_eq!(wrapped.adapter_payload(), b"vault:v1:fixture");

    projection
        .observe_key_state(
            key_ref.as_str(),
            ProjectedKeyStateObservation::new(ProjectedKeyState::Disabled, ObservedAt::new(1, 0).unwrap()),
        )
        .await
        .expect("observe disabled key");
    apply_events(&projection, bound.events()).await.expect("replay binding");
    assert_eq!(
        authorize_key_use(&view, &key_ref, &authenticated(), KeyUsage::Wrap).await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState))
    );

    // The locator is service-private and must not appear in the event record.
    let raw = store
        .read_stream(ReadStreamRequest {
            stream_id: "backend-1",
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read raw stream");
    assert!(!raw.events.is_empty());
    for stored in &raw.events {
        assert!(!String::from_utf8_lossy(&stored.event.content).contains("customer-key"));
    }

    // Commit a pause but deliberately leave the KV projection stale.
    let pause = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    let paused = repository
        .execute(&pause, bound.stream_position())
        .await
        .expect("pause commits");
    assert_eq!(
        authorize_key_use(&view, &key_ref, &authenticated(), KeyUsage::Wrap).await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
    );
    assert_eq!(
        transit
            .wrap_dek(&key_ref, Dek::from_bytes(Zeroizing::new([0x7a; 32])), &authenticated())
            .await
            .expect_err("pause must refuse wrap")
            .category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused)
    );
    provider.verify().await;

    apply_events(&projection, paused.events()).await.expect("project pause");
    let projected = projection
        .registration("backend-1")
        .await
        .expect("projection read")
        .expect("registration projected");
    assert_eq!(projected.admission, trogon_key_custody::ProjectedAdmission::Paused);

    let another_backend =
        RegisterKeyBackendCommand::new("backend-2", tenant_configuration("tenant-b")).expect("registration");
    let another = repository
        .register(&another_backend)
        .await
        .expect("register another backend");
    apply_events(&projection, another.events())
        .await
        .expect("project another backend");
    let validate = ValidateKeyBackendCommand::new("backend-2", connected_validation(1)).expect("validation");
    let validated = repository
        .execute(&validate, another.stream_position())
        .await
        .expect("validate another backend");
    apply_events(&projection, validated.events())
        .await
        .expect("project validation");
    let duplicate = BindExternalKeyCommand::new(
        "backend-2",
        "key-ref-1",
        "purpose-1",
        openbao_locator(),
        vec![trogonai_key_custody_proto::key_custody::v1alpha1::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("bind command");
    let duplicate = repository
        .execute(&duplicate, validated.stream_position())
        .await
        .expect("per-backend append");
    assert!(apply_events(&projection, duplicate.events()).await.is_err());
    assert_eq!(
        authorize_key_use(&view, &key_ref, &authenticated(), KeyUsage::Wrap).await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
    );
}
