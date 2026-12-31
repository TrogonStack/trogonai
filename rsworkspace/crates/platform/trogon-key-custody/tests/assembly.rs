#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::convert::Infallible;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use buffa::MessageField;
use testcontainers_modules::testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_decider_runtime::{CommandId, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_key_custody::default_key::SetDefaultKeyRequest;
use trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport;
use trogon_key_custody::registration_dispatch::{AuthenticatedTenant, BindExternalKeyRequest};
use trogon_key_custody::test_support::{connected_validation, openbao_access, openbao_locator, tenant_configuration};
use trogon_key_custody::{
    AssemblySetDefaultKeyError, DefaultKeyRoutingError, KeyCustodyAssembly, KeyCustodyProjection,
    KeyCustodyStoreConfig, KeyCustodyStoreError, KeyCustodyStores, KeyStateObservationSchedule, KvProjection,
    ObservedAt, OpenBaoKeyStateObservationError, OpenBaoTokenScope, OpenBaoTokenSource, PauseKeyBackendCommand,
    ProjectedKeyState, ProjectedKeyStateObservation, RegisterKeyBackendCommand, ScopedKeyCustodyAssemblyError,
    TenantAdminResolutionError, ValidateKeyBackendCommand, apply_events,
};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, Dek, KeyCapability, KeyOperationError, KeyPurpose, KeyUseDenialReason,
    ResourceId, ResourceTypeId, TenantId, UnwrapDek, WrapDek,
};
use trogon_key_management_openbao::{AdapterError, ClientIdentity, no_redirect_client};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_nats::test_support::{published_port, start_tied};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;
use zeroize::Zeroizing;

fn tenant() -> TenantId {
    TenantId::new("tenant-a").expect("tenant")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new("purpose-1").expect("purpose")
}

fn binding() -> AuthenticatedBinding {
    AuthenticatedBinding::new(
        tenant(),
        ResourceTypeId::new("resource-type").expect("resource type"),
        ResourceId::new("resource-1").expect("resource"),
        purpose(),
        BindingVersion::new(1).expect("binding version"),
    )
}

#[derive(Clone)]
struct ScopedTestTokens {
    scope: OpenBaoTokenScope,
    requests: Arc<AtomicUsize>,
}

impl ScopedTestTokens {
    fn new(scope: OpenBaoTokenScope) -> Self {
        Self {
            scope,
            requests: Arc::default(),
        }
    }

    fn request_count(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }
}

impl OpenBaoTokenSource for ScopedTestTokens {
    type Error = Infallible;

    fn scope(&self) -> OpenBaoTokenScope {
        self.scope
    }

    async fn token(&self, _: &pb::OpenBaoTransitAccess) -> Result<Zeroizing<String>, Self::Error> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        Ok(Zeroizing::new("fixture-token".to_owned()))
    }
}

#[derive(Clone)]
struct RecordingRegistrationTransport {
    client: reqwest::Client,
    endpoint: String,
    requests: Arc<AtomicUsize>,
}

impl OpenBaoAuthTransport for RecordingRegistrationTransport {
    type Http = reqwest::Client;
    type Error = Infallible;

    async fn transport(
        &self,
        access: &pb::OpenBaoTransitAccess,
        identity: Option<ClientIdentity>,
    ) -> Result<Self::Http, Self::Error> {
        assert_eq!(access.endpoint.as_option().unwrap().base_url, self.endpoint);
        assert!(identity.is_none());
        self.requests.fetch_add(1, Ordering::Relaxed);
        Ok(self.client.clone())
    }
}

#[test]
fn assembled_jetstream_openbao_custody_binds_routes_and_reconciles() {
    // The full async integration fixture exceeds libtest's default stack in debug builds.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("fixture runtime")
                .block_on(assembled_custody_fixture())
                .expect("assembled custody fixture");
        })
        .expect("fixture thread")
        .join()
        .expect("fixture completed");
}

async fn assembled_custody_fixture() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let jetstream = nats.jetstream().await;
    let container = start_tied(|| {
        GenericImage::new("openbao/openbao", "2.6.2")
            .with_exposed_port(8200.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Root Token:"))
            .with_env_var("BAO_DEV_ROOT_TOKEN_ID", "fixture-token")
            .with_cmd(["server", "-dev", "-dev-listen-address=0.0.0.0:8200"])
    })
    .await?;
    let endpoint = format!(
        "http://{}:{}",
        container.get_host().await?,
        published_port(&container, 8200).await
    );
    let client = no_redirect_client()?;
    client
        .post(format!("{endpoint}/v1/sys/mounts/transit"))
        .header("X-Vault-Token", "fixture-token")
        .json(&serde_json::json!({"type": "transit"}))
        .send()
        .await?
        .error_for_status()?;
    client
        .post(format!("{endpoint}/v1/transit/config/keys"))
        .header("X-Vault-Token", "fixture-token")
        .json(&serde_json::json!({"disable_upsert": true}))
        .send()
        .await?
        .error_for_status()?;
    client
        .post(format!("{endpoint}/v1/transit/keys/customer-key"))
        .header("X-Vault-Token", "fixture-token")
        .json(&serde_json::json!({"type": "aes256-gcm96"}))
        .send()
        .await?
        .error_for_status()?;

    let store_config = KeyCustodyStoreConfig::default();
    assert_ne!(
        store_config.projection_bucket, store_config.key_state_observations_bucket,
        "the durable observation store must not alias the rebuildable index"
    );
    let validation_tokens = ScopedTestTokens::new(OpenBaoTokenScope::Validation);
    let data_plane_tokens = ScopedTestTokens::new(OpenBaoTokenScope::DataPlane);
    let transport_requests = Arc::new(AtomicUsize::new(0));
    let assembly = KeyCustodyAssembly::open_with_scoped_tokens(
        jetstream.clone(),
        store_config,
        RecordingRegistrationTransport {
            client,
            endpoint: endpoint.clone(),
            requests: Arc::clone(&transport_requests),
        },
        validation_tokens.clone(),
        data_plane_tokens.clone(),
        Duration::from_secs(5),
    )
    .await?;

    let mut access = openbao_access();
    if let Some(pb::key_backend_access::Provider::OpenBaoTransit(openbao)) = access.provider.as_mut() {
        openbao.endpoint = MessageField::some(pb::OpenBaoEndpoint {
            base_url: endpoint.clone(),
        });
        openbao.transit_mount = MessageField::some(pb::OpenBaoTransitMount {
            value: "transit".to_string(),
        });
    }
    let mut configuration = tenant_configuration("tenant-a");
    configuration.access = MessageField::some(access);
    let register = RegisterKeyBackendCommand::new("backend-1", configuration)?;
    let registered = assembly.stores().registration.register(&register).await?;
    apply_events(&assembly.stores().projection, registered.events()).await?;
    let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1))?;
    let validated = assembly
        .stores()
        .registration
        .execute(&validate, registered.stream_position())
        .await?;
    apply_events(&assembly.stores().projection, validated.events()).await?;

    let bound = assembly
        .registration_dispatch()
        .bind_external_key(
            &AuthenticatedTenant::new(tenant()),
            BindExternalKeyRequest::new(
                CommandId::from_str("00000000-0000-0000-0000-0000000000aa")?,
                "backend-1",
                1,
                purpose(),
                openbao_locator(),
                vec![KeyCapability::EnvelopeWrapping],
            )?,
        )
        .await?;
    assert!(!bound.already_committed);
    assert_eq!(transport_requests.load(Ordering::Relaxed), 1);
    let validation_requests = validation_tokens.request_count();
    assert!(validation_requests > 0);
    assert_eq!(data_plane_tokens.request_count(), 0);

    let audited = assembly.audited_key_refs("backend-1").await?;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0].key_ref, bound.key_ref);
    assert_eq!(audited[0].tenant, tenant());
    assert_eq!(audited[0].purpose, purpose());

    let key_management = assembly.key_management();
    let wrapped = key_management
        .wrap_dek(&bound.key_ref, Dek::from_bytes(Zeroizing::new([0x42; 32])), &binding())
        .await?;
    let opened = key_management.unwrap_dek(&bound.key_ref, &wrapped, &binding()).await?;
    assert_eq!(opened.expose(), &[0x42; 32]);
    assert_eq!(validation_tokens.request_count(), validation_requests);
    assert!(data_plane_tokens.request_count() > 0);
    assert_eq!(transport_requests.load(Ordering::Relaxed), 3);

    // The default is policy for future envelopes only. Existing envelopes
    // keep the KeyRef stored with them.
    let other = AuthenticatedTenant::new(TenantId::new("tenant-b")?);
    let denied = assembly
        .set_default_key(
            &other,
            SetDefaultKeyRequest::new(
                CommandId::from_str("00000000-0000-0000-0000-0000000000bc")?,
                tenant(),
                purpose(),
                bound.key_ref.clone(),
                None,
            ),
        )
        .await
        .expect_err("another tenant must not administer this key");
    assert!(matches!(
        denied,
        AssemblySetDefaultKeyError::TenantAdmin(TenantAdminResolutionError::NotTenantAdmin(tenant)) if tenant == "tenant-b"
    ));

    let committed = assembly
        .set_default_key(
            &AuthenticatedTenant::new(tenant()),
            SetDefaultKeyRequest::new(
                CommandId::from_str("00000000-0000-0000-0000-0000000000bb")?,
                tenant(),
                purpose(),
                bound.key_ref.clone(),
                None,
            ),
        )
        .await?;
    assert!(!committed.already_committed);
    let resolved = assembly
        .default_keys()
        .resolve_for_new_envelope(&tenant(), &purpose())
        .await?;
    assert_eq!(resolved.key_ref, bound.key_ref);
    let rewrapped = key_management
        .wrap_dek(
            &resolved.key_ref,
            Dek::from_bytes(Zeroizing::new([0x24; 32])),
            &binding(),
        )
        .await?;
    assert_eq!(
        key_management
            .unwrap_dek(&bound.key_ref, &rewrapped, &binding())
            .await?
            .expose(),
        &[0x24; 32]
    );

    // Reconciliation records observed provider state only for the exact
    // committed binding. Decrypt-only refuses new wraps but still opens.
    assembly
        .reconcile_key_state(
            &bound.key_ref,
            ProjectedKeyStateObservation::new(ProjectedKeyState::DecryptOnly, ObservedAt::new(2, 0).unwrap()),
        )
        .await?;
    // Replaying the authoritative history repairs the index without
    // overwriting the observed provider state.
    assert!(assembly.catch_up_projection().await? >= 3);

    // The observation lives only in its dedicated durable bucket, and an
    // index rebuild keeps the provider veto.
    let observation_key = format!(
        "key-state.{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bound.key_ref.as_str())
    );
    assert!(
        assembly
            .stores()
            .key_state_observations
            .get(&observation_key)
            .await?
            .is_some()
    );
    assert!(
        assembly
            .stores()
            .projection
            .index_store()
            .get(&observation_key)
            .await?
            .is_none()
    );
    let rebuilt_index = jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "REBUILT_KEY_CUSTODY_INDEX".to_string(),
            ..Default::default()
        })
        .await?;
    let rebuilt = KvProjection::with_observation_store(rebuilt_index, assembly.stores().key_state_observations.clone());
    assert!(assembly.stores().catch_up_projection_into(&rebuilt).await? >= 3);
    assert_eq!(
        rebuilt
            .binding(bound.key_ref.as_str())
            .await?
            .expect("rebuilt binding")
            .state,
        ProjectedKeyState::DecryptOnly
    );

    for observed_at in [ObservedAt::new(1, 0).unwrap(), ObservedAt::new(2, 0).unwrap()] {
        assembly
            .reconcile_key_state(
                &bound.key_ref,
                ProjectedKeyStateObservation::new(ProjectedKeyState::Active, observed_at),
            )
            .await?;
    }
    assert_eq!(
        key_management
            .wrap_dek(&bound.key_ref, Dek::from_bytes(Zeroizing::new([0x11; 32])), &binding())
            .await
            .expect_err("decrypt-only must refuse wrap")
            .category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState)
    );
    assert_eq!(
        key_management
            .unwrap_dek(&bound.key_ref, &wrapped, &binding())
            .await?
            .expose(),
        &[0x42; 32]
    );

    // Owner read-back is joined to the committed KeyRef and stays private
    // from another tenant.
    let owner = AuthenticatedTenant::new(tenant());
    assert_eq!(
        assembly.owner_locator(&owner, &bound.key_ref).await?,
        Some(openbao_locator())
    );
    let other = AuthenticatedTenant::new(TenantId::new("tenant-b")?);
    assert_eq!(assembly.owner_locator(&other, &bound.key_ref).await?, None);

    // The locator never enters the authoritative event history.
    let raw = assembly
        .stores()
        .registration
        .store()
        .read_stream(ReadStreamRequest {
            stream_id: "backend-1",
            from: ReadFrom::Beginning,
        })
        .await?;
    assert!(!raw.events.is_empty());
    for stored in &raw.events {
        assert!(!String::from_utf8_lossy(&stored.event.content).contains("customer-key"));
    }

    // A committed pause is observed through the authoritative registration
    // even if the projection is deliberately left stale.
    let requests_before_observation = transport_requests.load(Ordering::Relaxed);
    let observation = assembly.observe_key_state(&bound.key_ref).await?;
    assert_eq!(observation.state, ProjectedKeyState::Active);
    let provider_requests_before_pause = transport_requests.load(Ordering::Relaxed);
    assert_eq!(provider_requests_before_pause, requests_before_observation + 1);
    let pause = PauseKeyBackendCommand::new("backend-1")?;
    let paused = assembly
        .stores()
        .registration
        .execute(&pause, bound.stream_position)
        .await?;
    assert!(paused.stream_position() > bound.stream_position);
    assert_eq!(
        key_management
            .wrap_dek(&bound.key_ref, Dek::from_bytes(Zeroizing::new([0x33; 32])), &binding())
            .await
            .expect_err("paused backend must refuse wrap")
            .category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused)
    );
    assert!(matches!(
        key_management
            .unwrap_dek(&bound.key_ref, &wrapped, &binding())
            .await
            .expect_err("paused backend must refuse unwrap"),
        AdapterError::Failure(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
    ));

    // The default and the observation scheduler see the same committed pause
    // immediately, without waiting for projection catch-up.
    let error = assembly
        .default_keys()
        .resolve_for_new_envelope(&tenant(), &purpose())
        .await
        .expect_err("paused backend must refuse default resolution");
    assert!(matches!(
        error,
        DefaultKeyRoutingError::Admission(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
    ));
    let pass = assembly
        .observe_committed_key_states("backend-1", KeyStateObservationSchedule::new(1)?, None)
        .await?;
    assert_eq!(pass.attempted, 1);
    assert_eq!(pass.deferred, 0);
    assert!(pass.observed.is_empty());
    assert_eq!(pass.failures.len(), 1);
    assert!(matches!(
        &pass.failures[0].error,
        OpenBaoKeyStateObservationError::Paused
    ));
    assert_eq!(
        transport_requests.load(Ordering::Relaxed),
        provider_requests_before_pause
    );
    Ok(())
}

#[tokio::test]
async fn scoped_assembly_refuses_swapped_token_sources() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let swapped = KeyCustodyAssembly::open_with_scoped_tokens(
        nats.jetstream().await,
        KeyCustodyStoreConfig::default(),
        no_redirect_client()?,
        ScopedTestTokens::new(OpenBaoTokenScope::DataPlane),
        ScopedTestTokens::new(OpenBaoTokenScope::Validation),
        Duration::from_secs(5),
    )
    .await;
    assert!(matches!(
        swapped,
        Err(ScopedKeyCustodyAssemblyError::TokenScope {
            expected: OpenBaoTokenScope::Validation,
            actual: OpenBaoTokenScope::DataPlane,
        })
    ));
    Ok(())
}

#[tokio::test]
async fn observation_bucket_must_not_alias_the_rebuildable_index() -> Result<(), Box<dyn std::error::Error>> {
    let nats = JetStreamTestServer::start().await;
    let jetstream = nats.jetstream().await;
    let mut config = KeyCustodyStoreConfig::default();
    config.key_state_observations_bucket = config.projection_bucket.clone();

    let error = KeyCustodyStores::open(jetstream, config)
        .await
        .err()
        .expect("aliased observation bucket");

    assert!(matches!(
        error,
        KeyCustodyStoreError::ObservationBucketAliasesIndex { .. }
    ));
    Ok(())
}
