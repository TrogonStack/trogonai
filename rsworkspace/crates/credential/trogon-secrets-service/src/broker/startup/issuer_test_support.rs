//! Test authorities for configured Session and journal custody.
use super::{NativeConnectorStartup, connector_authorities::ConnectorAuthorityConfig};
use crate::broker::store::{RESTORE_FENCE_BUCKET as BROKER_RESTORE_BUCKET, RestoreFence as BrokerRestoreFence};
use crate::{StaticTenantOwners, TenantAccount};
use async_nats::jetstream::{kv, stream::StorageType};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::path::Path;
use std::time::Duration;
use trogon_credential_domain::CredentialOwnerId;
use trogon_key_custody::{KeyCustodyStoreConfig, KeyCustodyStores, SEALING_KEY_INVALIDATIONS_BUCKET};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::{env::InMemoryEnv, fs::MemFs};

pub(super) fn config_file(history: &str, restore: &str) -> String {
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

pub(super) fn read_config(document: String) -> ConnectorAuthorityConfig {
    let fs = MemFs::new();
    let path = Path::new("/etc/trogon/connector-authorities.toml");
    fs.insert(path, document);
    let env = InMemoryEnv::new();
    env.set("NATS_TLS_DISABLED", "true");
    ConnectorAuthorityConfig::load(path, &fs, &env).expect("connector authority config")
}

pub(super) fn fixture_jwt(fs: &MemFs) {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#);
    let claims = URL_SAFE_NO_PAD.encode(br#"{"sub":"fixture"}"#);
    let signature = URL_SAFE_NO_PAD.encode([1_u8, 2, 3]);
    fs.insert("/fixture/key-custody.jwt", format!("{header}.{claims}.{signature}\n"));
}

pub(super) fn authorized_owners(tenant: &TenantAccount) -> StaticTenantOwners {
    StaticTenantOwners::new().with_owner(tenant.clone(), CredentialOwnerId::new("project-1").expect("owner"))
}

pub(super) async fn provision_protected_invalidations(js: &async_nats::jetstream::Context) {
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

pub(super) async fn provisioned_startup(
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
