#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::kv;
use async_nats::jetstream::stream::StorageType;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use nkeys::KeyPair;
use trogon_credential_domain::CredentialOwnerId;
use trogon_key_custody::openbao_binding_validation::{
    OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport, StaticJwtCredential,
};
use trogon_key_custody::session_generation::{
    SEALING_DATA_KEYS_BUCKET, SessionGenerationCustody as SessionGenerationCustodyPort,
};
use trogon_key_custody::{
    KEY_CUSTODY_STREAM, KeyCustodyStoreConfig, KeyCustodyStores, OpenBaoTokenScope, OpenBaoTokenSource,
    SEALING_KEY_INVALIDATIONS_BUCKET, StaticOpenBaoToken,
};
use trogon_key_management_openbao::{PublicEgress, SystemDnsResolver};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::{DataKeyRef, Generation, StoreName};
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;

use super::super::connector_authorities::ConnectorAuthorityConfig;
use super::super::{BrokerStartupError, NativeConnectorStartup};
use super::ConfiguredSessionGenerationCustody;
use crate::broker::store::{RESTORE_FENCE_BUCKET as BROKER_RESTORE_BUCKET, RestoreFence as BrokerRestoreFence};
use crate::session_generation_custody::SessionGenerationCustodyError;
use crate::session_lease_access::SESSION_EVENTS_STORE;
use crate::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use crate::session_lease_startup::{SessionLeaseStartup, SessionLeaseStartupPolicy};
use crate::{SessionInvalidationPublisher, StaticTenantOwners, TenantAccount};

fn config_file(history: &str, restore: &str) -> String {
    format!(
        r#"
[history_nats]
url = "{history}"
[relay_restore_nats]
url = "{restore}"
[locations]
audit_stream = "CONNECTION_AUDIT"
[locations.grants]
events_stream = "CONNECTOR_GRANTS_TEST"
snapshots_bucket = "GRANTS_SNAPSHOTS"
subject_prefix = "connection-grants"
[locations.permits]
events_stream = "CONNECTOR_PERMITS_TEST"
snapshots_bucket = "PERMITS_SNAPSHOTS"
subject_prefix = "connection-permissions"
[locations.relay]
events_stream = "CONNECTOR_RELAY_TEST"
snapshots_bucket = "RELAY_SNAPSHOTS"
subject_prefix = "relay.journal"
"#
    )
}

fn read_config(document: String) -> ConnectorAuthorityConfig {
    let fs = MemFs::new();
    let path = Path::new("/etc/trogon/connector-authorities.toml");
    fs.insert(path, document);
    let env = InMemoryEnv::new();
    env.set("NATS_TLS_DISABLED", "true");
    ConnectorAuthorityConfig::load(path, &fs, &env).expect("connector authority config")
}

fn policy_for(tenant: &TenantAccount) -> SessionLeaseStartupPolicy {
    let wire = SessionLeaseSectionWire {
        boot_file: None,
        enabled: Some(true),
        tenant: Some(tenant.as_str().to_owned()),
        capacity: Some(1),
        grants: vec![SessionLeaseGrantWire {
            service: "session-writer".to_owned(),
            operation: "seal".to_owned(),
        }],
    };
    match SessionLeaseStartup::from_wire(wire, &InMemoryEnv::new()).expect("policy") {
        SessionLeaseStartup::Enabled(policy) => policy,
        SessionLeaseStartup::Disabled => panic!("expected enabled Session lease policy"),
    }
}

fn fixture_jwt(fs: &MemFs) {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#);
    let claims = URL_SAFE_NO_PAD.encode(br#"{"sub":"fixture"}"#);
    let signature = URL_SAFE_NO_PAD.encode([1_u8, 2, 3]);
    fs.insert("/fixture/key-custody.jwt", format!("{header}.{claims}.{signature}\n"));
}

fn authorized_owners(tenant: &TenantAccount) -> StaticTenantOwners {
    StaticTenantOwners::new().with_owner(tenant.clone(), CredentialOwnerId::new("project-1").expect("owner"))
}

async fn provision_protected_invalidations(js: &async_nats::jetstream::Context) {
    js.create_key_value(kv::Config {
        bucket: SEALING_KEY_INVALIDATIONS_BUCKET.into(),
        history: 1,
        max_age: Duration::from_secs(3600),
        storage: StorageType::File,
        num_replicas: 1,
        ..Default::default()
    })
    .await
    .expect("provision protected SEALING_KEY_INVALIDATIONS");
}

async fn bind_protected_publisher(js: async_nats::jetstream::Context) -> SessionInvalidationPublisher {
    SessionInvalidationPublisher::bind_with_replicas(js, 1)
        .await
        .expect("bind protected Session invalidation publisher")
}

async fn provisioned_startup(
    tenants: StaticTenantOwners,
) -> (NativeConnectorStartup, JetStreamTestServer, JetStreamTestServer) {
    let connector = JetStreamTestServer::start_with_atomic_batches().await;
    let key_custody = JetStreamTestServer::start_with_atomic_batches().await;
    let connector_js = connector.jetstream().await;
    let key_js = key_custody.jetstream().await;
    KeyCustodyStores::open(key_js.clone(), KeyCustodyStoreConfig::default())
        .await
        .expect("provision key custody");
    provision_protected_invalidations(&key_js).await;
    let restore_bucket = connector_js
        .create_key_value(kv::Config {
            bucket: BROKER_RESTORE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("restore fence");
    let document = format!(
        "{}\n[key_custody_nats]\nurl = \"{}\"\n[key_custody_data_plane]\nworkload_jwt_file = \"/fixture/key-custody.jwt\"\ntimeout_ms = 1000\n",
        config_file(connector.address(), connector.address()),
        key_custody.address(),
    );
    let startup = NativeConnectorStartup {
        config: read_config(document),
        restore_fence: BrokerRestoreFence::new(restore_bucket),
        tenants,
    };
    (startup, connector, key_custody)
}

#[tokio::test]
async fn configured_custody_binds_policy_tenant_series_publisher_and_live_admission() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let (startup, connector, key_custody) = provisioned_startup(authorized_owners(&tenant)).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await).await;
    let policy = policy_for(&tenant);
    let fs = Arc::new(MemFs::new());
    fixture_jwt(&fs);

    let custody = startup
        .open_configured_session_generation_custody(&policy, fs, publisher)
        .await
        .expect("configured Session generation custody");

    assert_eq!(custody.tenant().as_str(), tenant.as_str());
    assert_eq!(custody.series().tenant().as_str(), tenant.as_str());
    assert!(
        matches!(
            custody.series().store(),
            StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS_STORE
        ),
        "issuer custody must bind the trusted SESSION_EVENTS series"
    );
    assert_eq!(
        custody.series().to_string(),
        format!("{}.{}", tenant.as_str(), SESSION_EVENTS_STORE)
    );

    // Fail closed on live admission with an empty Key Custody view: prepare
    // never invents keys and never reaches the generation registry.
    let generation = Generation::new(1).expect("generation");
    let key_ref = DataKeyRef::new(custody.series().clone(), generation);
    assert!(matches!(
        SessionGenerationCustodyPort::prepare(&custody, &key_ref).await,
        Err(SessionGenerationCustodyError::Denied | SessionGenerationCustodyError::Unavailable)
    ));

    // The factory must not create or initialize SEALING_DATA_KEYS.
    let sealing_stream = format!("KV_{SEALING_DATA_KEYS_BUCKET}");
    assert!(
        key_custody
            .jetstream()
            .await
            .get_stream(KEY_CUSTODY_STREAM)
            .await
            .is_ok()
    );
    assert!(
        key_custody
            .jetstream()
            .await
            .get_stream(sealing_stream.clone())
            .await
            .is_err(),
        "configured custody must never create the generation registry on Key Custody NATS"
    );
    assert!(
        connector.jetstream().await.get_stream(sealing_stream).await.is_err(),
        "configured custody must never create the generation registry on Connector NATS"
    );
    let _typed: ConfiguredSessionGenerationCustody = custody;
}

#[tokio::test]
async fn configured_custody_rejects_unmatched_policy_tenant_before_authorities() {
    let policy_tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("policy tenant");
    let foreign = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("foreign tenant");
    let (startup, _connector, key_custody) = provisioned_startup(authorized_owners(&foreign)).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await).await;
    // No JWT and no data-plane call should run: unmatched tenant fails first.
    assert!(matches!(
        startup
            .open_configured_session_generation_custody(&policy_for(&policy_tenant), Arc::new(MemFs::new()), publisher)
            .await,
        Err(BrokerStartupError::UnauthorizedSessionLeaseTenant)
    ));

    let (empty_startup, _connector, key_custody) = provisioned_startup(StaticTenantOwners::new()).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await).await;
    assert!(matches!(
        empty_startup
            .open_configured_session_generation_custody(&policy_for(&policy_tenant), Arc::new(MemFs::new()), publisher)
            .await,
        Err(BrokerStartupError::UnauthorizedSessionLeaseTenant)
    ));
}

#[tokio::test]
async fn configured_custody_fails_closed_without_data_plane_settings() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let connector = JetStreamTestServer::start_with_atomic_batches().await;
    let key_custody = JetStreamTestServer::start_with_atomic_batches().await;
    let connector_js = connector.jetstream().await;
    let key_js = key_custody.jetstream().await;
    KeyCustodyStores::open(key_js.clone(), KeyCustodyStoreConfig::default())
        .await
        .expect("provision key custody");
    provision_protected_invalidations(&key_js).await;
    let restore_bucket = connector_js
        .create_key_value(kv::Config {
            bucket: BROKER_RESTORE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("restore fence");
    let document = format!(
        "{}\n[key_custody_nats]\nurl = \"{}\"\n",
        config_file(connector.address(), connector.address()),
        key_custody.address(),
    );
    let startup = NativeConnectorStartup {
        config: read_config(document),
        restore_fence: BrokerRestoreFence::new(restore_bucket),
        tenants: authorized_owners(&tenant),
    };
    let publisher = bind_protected_publisher(key_js).await;
    let policy = policy_for(&tenant);
    assert!(matches!(
        startup
            .open_configured_session_generation_custody(&policy, Arc::new(MemFs::new()), publisher)
            .await,
        Err(BrokerStartupError::MissingKeyCustodyDataPlane)
    ));
}

#[tokio::test]
async fn configured_custody_requires_a_data_plane_token_scope() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let (startup, _connector, key_custody) = provisioned_startup(authorized_owners(&tenant)).await;
    let policy = policy_for(&tenant);
    let timeout = std::time::Duration::from_secs(1);
    let transport = OpenBaoRegistrationTransport::new(SystemDnsResolver, PublicEgress, timeout);

    assert_eq!(
        StaticOpenBaoToken::new(String::new()).scope(),
        OpenBaoTokenScope::Unspecified
    );
    assert!(matches!(
        startup
            .open_token_set_envelope(transport.clone(), StaticOpenBaoToken::new(String::new()), timeout)
            .await,
        Err(BrokerStartupError::KeyCustodyTokenScope)
    ));

    let tokens =
        OpenBaoRegistrationTokenSource::data_plane(StaticJwtCredential::new(String::new()), transport.clone(), timeout);
    assert_eq!(tokens.scope(), OpenBaoTokenScope::DataPlane);

    // The Session generation factory reuses the same data-plane gate as the
    // configured envelope path: a missing JWT file fails before OpenBao calls.
    let fs = Arc::new(MemFs::new());
    let publisher = bind_protected_publisher(key_custody.jetstream().await).await;
    assert!(matches!(
        startup
            .open_configured_session_generation_custody(&policy, fs.clone(), publisher)
            .await,
        Err(BrokerStartupError::KeyCustodyWorkloadJwt(_))
    ));
    fixture_jwt(&fs);
    let publisher = bind_protected_publisher(key_custody.jetstream().await).await;
    let custody = startup
        .open_configured_session_generation_custody(&policy, fs, publisher)
        .await
        .expect("data-plane scoped custody");
    assert_eq!(custody.tenant().as_str(), tenant.as_str());
    assert_eq!(
        custody.series().to_string(),
        format!("{}.{}", tenant.as_str(), SESSION_EVENTS_STORE)
    );
}

#[test]
fn trusted_session_series_matches_policy_tenant() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let policy = policy_for(&tenant);
    let (custody_tenant, series) = super::trusted_session_series(policy.tenant()).expect("series");
    assert_eq!(custody_tenant.as_str(), tenant.as_str());
    assert_eq!(series.tenant().as_str(), tenant.as_str());
    assert!(matches!(
        series.store(),
        StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS_STORE
    ));
}

#[test]
fn require_authorized_policy_tenant_uses_holding_presence() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let foreign = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("foreign");
    assert!(matches!(
        super::require_authorized_policy_tenant(&StaticTenantOwners::new(), &tenant),
        Err(BrokerStartupError::UnauthorizedSessionLeaseTenant)
    ));
    assert!(matches!(
        super::require_authorized_policy_tenant(&authorized_owners(&foreign), &tenant),
        Err(BrokerStartupError::UnauthorizedSessionLeaseTenant)
    ));
    assert!(super::require_authorized_policy_tenant(&authorized_owners(&tenant), &tenant).is_ok());
}
