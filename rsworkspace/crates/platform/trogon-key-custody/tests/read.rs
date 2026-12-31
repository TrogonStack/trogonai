#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::str::FromStr;
use std::time::Duration;

use async_nats::jetstream::kv;
use async_nats::jetstream::stream::{Config, RetentionPolicy, StorageType};
use trogon_decider_runtime::CommandId;
use trogon_key_custody::default_key::{AuthenticatedTenantAdmin, DefaultKeyDispatch, SetDefaultKeyRequest};
use trogon_key_custody::openbao_binding_validation::{ProtectedBindingRecordKey, ProtectedBindingRecords};
use trogon_key_custody::test_support::{
    binding_validation, connected_validation, openbao_locator, tenant_configuration,
};
use trogon_key_custody::{
    AdmissionView, BindExternalKeyCommand, KEY_CUSTODY_EVENT_SUBJECT_PREFIX, KeyCustodyProjection, KeyCustodyRead,
    KeyCustodyStoreConfig, KeyCustodyStoreError, KeyCustodyStores, ObservedAt, ProjectedKeyState,
    ProjectedKeyStateObservation, RegisterKeyBackendCommand, RepositoryRegistrationReader, StaticOpenBaoToken,
    ValidateKeyBackendCommand, apply_events,
};
use trogon_key_management::{KeyPurpose, KeyRef, TenantId};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

fn tenant() -> TenantId {
    TenantId::new("tenant-a").expect("tenant")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new("purpose-1").expect("purpose")
}

fn key_ref() -> KeyRef {
    KeyRef::new("key-ref-1").expect("key ref")
}

async fn assert_storage_absent(js: &async_nats::jetstream::Context, config: &KeyCustodyStoreConfig) {
    for stream in ["KEY_CUSTODY_EVENTS", "KEY_CUSTODY_DEFAULT_KEY_EVENTS"] {
        assert!(
            js.get_stream(stream).await.is_err(),
            "stream {stream} must not be created"
        );
    }
    for bucket in [
        &config.registration_snapshots_bucket,
        &config.default_key_snapshots_bucket,
        &config.projection_bucket,
        &config.key_state_observations_bucket,
        &config.key_ref_claims_bucket,
        &config.binding_records_bucket,
    ] {
        assert!(
            js.get_key_value(bucket.clone()).await.is_err(),
            "bucket {bucket} must not be created"
        );
    }
}

async fn commit_registration_and_default(stores: &KeyCustodyStores) -> Result<(), Box<dyn std::error::Error>> {
    let register = RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a"))?;
    let registered = stores.registration.register(&register).await?;
    apply_events(&stores.projection, registered.events()).await?;

    let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1))?;
    let validated = stores
        .registration
        .execute(&validate, registered.stream_position())
        .await?;
    apply_events(&stores.projection, validated.events()).await?;

    let bind = BindExternalKeyCommand::new(
        "backend-1",
        "key-ref-1",
        "purpose-1",
        openbao_locator(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )?;
    let bound = stores.registration.execute(&bind, validated.stream_position()).await?;
    apply_events(&stores.projection, bound.events()).await?;

    let admission = AdmissionView::new(
        stores.projection.clone(),
        RepositoryRegistrationReader::new(stores.registration.clone()),
    );
    let dispatch = DefaultKeyDispatch::new(stores.default_keys.clone(), admission);
    let committed = dispatch
        .set_default_key(
            &AuthenticatedTenantAdmin::new(tenant()),
            SetDefaultKeyRequest::new(
                CommandId::from_str("00000000-0000-0000-0000-0000000000c1")?,
                tenant(),
                purpose(),
                key_ref(),
                None,
            ),
        )
        .await?;
    assert!(!committed.already_committed);
    Ok(())
}

#[tokio::test]
async fn read_only_open_attaches_to_existing_kms_state() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let config = KeyCustodyStoreConfig::default();
    let stores = KeyCustodyStores::open(js.clone(), config.clone()).await?;
    commit_registration_and_default(&stores).await?;

    let locator_key = ProtectedBindingRecordKey::binding_locator(&key_ref());
    let locator_record = b"protected locator record".to_vec();
    stores
        .binding_records
        .create(&locator_key, locator_record.clone())
        .await?;

    let read = KeyCustodyRead::open(js, config).await?;
    let current = read
        .default_keys()
        .latest_default(tenant().as_str(), purpose().as_str())
        .await?
        .expect("current default");
    assert_eq!(current.key_ref, key_ref().as_str());
    assert_eq!(
        read.default_key_router()
            .resolve_for_new_envelope(&tenant(), &purpose())
            .await?
            .key_ref,
        key_ref()
    );

    let projected = read
        .projection()
        .binding(key_ref().as_str())
        .await?
        .expect("projected binding");
    assert_eq!(projected.state, ProjectedKeyState::Active);
    assert_eq!(
        read.admission().routed_key(&key_ref()).await?.key_backend_id,
        "backend-1"
    );
    assert_eq!(read.binding_records().get(&locator_key).await?, Some(locator_record));
    let _key_management = read.key_management(
        reqwest::Client::new(),
        StaticOpenBaoToken::new("fixture-token"),
        Duration::from_secs(1),
    );

    stores
        .projection
        .observe_key_state(
            key_ref().as_str(),
            ProjectedKeyStateObservation::new(ProjectedKeyState::DecryptOnly, ObservedAt::new(2, 0).unwrap()),
        )
        .await?;
    assert_eq!(
        read.projection()
            .binding(key_ref().as_str())
            .await?
            .expect("observed binding")
            .state,
        ProjectedKeyState::DecryptOnly
    );
    Ok(())
}

#[tokio::test]
async fn read_only_open_does_not_reconcile_the_projection() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let config = KeyCustodyStoreConfig::default();
    let stores = KeyCustodyStores::open(js.clone(), config.clone()).await?;
    let register = RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a"))?;
    stores.registration.register(&register).await?;

    let read = KeyCustodyStores::open_read_only(js, config).await?;

    assert!(read.projection().registration("backend-1").await?.is_none());
    assert!(
        read.registration()
            .load("backend-1")
            .await?
            .state
            .registration()
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn read_only_open_refuses_missing_storage_without_creating_it() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let config = KeyCustodyStoreConfig::default();

    let error = KeyCustodyRead::open(js.clone(), config.clone())
        .await
        .err()
        .expect("missing storage must be refused");

    assert!(matches!(error, KeyCustodyStoreError::ReadStreamUnavailable { .. }));
    assert_storage_absent(&js, &config).await;
    Ok(())
}

#[tokio::test]
async fn read_only_open_rejects_aliased_observation_storage_before_lookup() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let mut config = KeyCustodyStoreConfig::default();
    config.key_state_observations_bucket = config.projection_bucket.clone();

    let error = KeyCustodyRead::open(js.clone(), config.clone())
        .await
        .err()
        .expect("aliased observation storage must be refused");

    assert!(matches!(
        error,
        KeyCustodyStoreError::ObservationBucketAliasesIndex { .. }
    ));
    assert_storage_absent(&js, &config).await;
    Ok(())
}

#[tokio::test]
async fn read_only_open_refuses_a_missing_bucket_without_creating_it() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let mut config = KeyCustodyStoreConfig::default();
    KeyCustodyStores::open(js.clone(), config.clone()).await?;
    let missing = "missing_binding_records".to_string();
    config.binding_records_bucket = missing.clone();

    let error = KeyCustodyRead::open(js.clone(), config)
        .await
        .err()
        .expect("missing bucket must be refused");

    assert!(matches!(
        error,
        KeyCustodyStoreError::ReadBucketUnavailable { bucket, .. } if bucket == missing
    ));
    assert!(js.get_key_value(missing).await.is_err());
    Ok(())
}

#[tokio::test]
async fn read_only_open_refuses_an_incompatible_stream_without_repairing_it() -> Result<(), Box<dyn std::error::Error>>
{
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    js.create_stream(Config {
        name: "KEY_CUSTODY_EVENTS".to_string(),
        subjects: vec!["wrong.subject.>".to_string()],
        retention: RetentionPolicy::Limits,
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        storage: StorageType::File,
        ..Default::default()
    })
    .await?;

    let error = KeyCustodyRead::open(js.clone(), KeyCustodyStoreConfig::default())
        .await
        .err()
        .expect("incompatible stream must be refused");

    assert!(matches!(error, KeyCustodyStoreError::ReadStreamContract { .. }));
    let stream = js.get_stream("KEY_CUSTODY_EVENTS").await?;
    assert_eq!(stream.cached_info().config.subjects, vec!["wrong.subject.>"]);
    Ok(())
}

#[tokio::test]
async fn read_only_open_refuses_an_unprotected_authoritative_history() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    js.create_stream(Config {
        name: "KEY_CUSTODY_EVENTS".to_string(),
        subjects: vec![format!("{KEY_CUSTODY_EVENT_SUBJECT_PREFIX}.>")],
        retention: RetentionPolicy::Limits,
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        storage: StorageType::Memory,
        ..Default::default()
    })
    .await?;

    let error = KeyCustodyRead::open(js, KeyCustodyStoreConfig::default())
        .await
        .err()
        .expect("memory history must be refused");

    assert!(matches!(error, KeyCustodyStoreError::ReadStreamHistory { .. }));
    Ok(())
}

#[tokio::test]
async fn read_only_open_refuses_non_durable_buckets() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let mut config = KeyCustodyStoreConfig::default();
    KeyCustodyStores::open(js.clone(), config.clone()).await?;

    let memory_bucket = "read_only_memory_projection".to_string();
    js.create_key_value(kv::Config {
        bucket: memory_bucket.clone(),
        history: 1,
        storage: StorageType::Memory,
        ..Default::default()
    })
    .await?;
    config.projection_bucket = memory_bucket.clone();
    let error = KeyCustodyRead::open(js.clone(), config.clone())
        .await
        .err()
        .expect("memory bucket must be refused");
    assert!(matches!(
        error,
        KeyCustodyStoreError::BucketNotDurable { bucket } if bucket == memory_bucket
    ));

    let expiring_bucket = "read_only_expiring_projection".to_string();
    js.create_key_value(kv::Config {
        bucket: expiring_bucket.clone(),
        history: 1,
        max_age: Duration::from_secs(60),
        ..Default::default()
    })
    .await?;
    config.projection_bucket = expiring_bucket.clone();
    let error = KeyCustodyRead::open(js, config)
        .await
        .err()
        .expect("expiring bucket must be refused");
    assert!(matches!(
        error,
        KeyCustodyStoreError::BucketNotDurable { bucket } if bucket == expiring_bucket
    ));
    Ok(())
}

#[tokio::test]
async fn read_only_open_refuses_a_bucket_with_the_wrong_history() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let js = nats.jetstream().await;
    let mut config = KeyCustodyStoreConfig::default();
    KeyCustodyStores::open(js.clone(), config.clone()).await?;
    let history_bucket = "read_only_history_projection".to_string();
    js.create_key_value(kv::Config {
        bucket: history_bucket.clone(),
        history: 2,
        ..Default::default()
    })
    .await?;
    config.projection_bucket = history_bucket;

    let error = KeyCustodyRead::open(js, config)
        .await
        .err()
        .expect("wrong history must be refused");

    assert!(matches!(error, KeyCustodyStoreError::ReadBucketContract { .. }));
    Ok(())
}
