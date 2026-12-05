use async_nats::jetstream::kv;
use tokio_util::sync::CancellationToken;
use trogon_nats::test_support::JetStreamTestServer;

use super::*;
use crate::broker::store::{BrokerStoreConfig, RESTORE_FENCE_BUCKET};

#[tokio::test]
async fn the_native_broker_opens_protected_stores_and_serves_until_shutdown() {
    let history = JetStreamTestServer::start().await;
    let restore = JetStreamTestServer::start().await;
    let restore_js = restore.jetstream().await;
    let bucket = restore_js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("create restore fence bucket");
    RestoreFence::new(bucket)
        .advance()
        .await
        .expect("initialize restore fence");
    let restore_fence = RestoreFence::open(&restore_js).await.expect("open restore fence");
    let stores = BrokerStoreConfig {
        acquisition_stream: "CUSTOM_BROKER_ACQUISITION".to_owned(),
        custody_stream: "CUSTOM_BROKER_CUSTODY".to_owned(),
    };
    let broker = NativeBroker::new(stores, restore_fence, StaticTenantOwners::new());
    let shutdown = CancellationToken::new();
    let serving = tokio::spawn(broker.serve(history.client().await, AdmissionLimit::default(), shutdown.clone()));

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let jetstream = history.jetstream().await;
            let acquisition = jetstream.get_stream("CUSTOM_BROKER_ACQUISITION").await;
            let custody = jetstream.get_stream("CUSTOM_BROKER_CUSTODY").await;
            let acquisition_snapshots = jetstream.get_key_value("CUSTOM_BROKER_ACQUISITION_SNAPSHOTS").await;
            let custody_snapshots = jetstream.get_key_value("CUSTOM_BROKER_CUSTODY_SNAPSHOTS").await;
            if acquisition.is_ok() && custody.is_ok() && acquisition_snapshots.is_ok() && custody_snapshots.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("broker stores were opened");

    shutdown.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn prepare_reads_the_independently_governed_restore_fence() {
    use std::path::Path;
    use std::sync::Arc;

    use trogon_secret_store::OpenBaoAppRole;
    use trogon_std::SecretString;
    use trogon_std::env::InMemoryEnv;
    use trogon_std::fs::MemFs;

    use crate::{ConfigSetting, ReleaseSources, ServiceArgs, ServiceConfig, StaticReleasePolicies, XkeySealer};

    let restore = JetStreamTestServer::start().await;
    let restore_js = restore.jetstream().await;
    let bucket = restore_js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("create restore fence bucket");
    RestoreFence::new(bucket)
        .advance()
        .await
        .expect("initialize restore fence");

    let env = InMemoryEnv::new();
    for (setting, value) in [
        (ConfigSetting::NatsUrl, "nats://nats.internal:4222"),
        (ConfigSetting::NatsTlsDisabled, "true"),
        (ConfigSetting::OpenBaoAddress, "https://openbao.internal:8200"),
        (ConfigSetting::OpenBaoMount, "secret"),
        (ConfigSetting::OpenBaoRoleId, "role"),
        (ConfigSetting::OpenBaoSecretIdFile, "/run/secrets/secret-id"),
        (ConfigSetting::OpenBaoChildTokenRole, "secrets-release"),
        (ConfigSetting::OpenBaoChildTokenPolicy, "secrets-release-read"),
        (ConfigSetting::TenantOwnersFile, "/etc/trogon/tenant-owners.toml"),
        (ConfigSetting::ReleasePoliciesFile, "/etc/trogon/release-policies.toml"),
        (ConfigSetting::XkeySeed, "env://FAKE_XKEY_SEED"),
        (ConfigSetting::AuditTenant, "acme"),
        (ConfigSetting::AuditProject, "platform"),
        (ConfigSetting::AuditInstance, "secrets-0"),
        (ConfigSetting::BrokerEnabled, "true"),
    ] {
        env.set(setting.env(), value);
    }
    env.set(ConfigSetting::BrokerRestoreNatsUrl.env(), restore.address());
    let config = ServiceConfig::resolve(&ServiceArgs::default(), &env, &MemFs::new()).unwrap();

    let fs = MemFs::new();
    fs.insert("/run/secrets/secret-id", "secret-id");
    let seed = nkeys::XKey::new().seed().unwrap();
    let sources = ReleaseSources {
        tenant_owners: StaticTenantOwners::new(),
        policies: StaticReleasePolicies::new(),
        sealer: XkeySealer::from_seed(&SecretString::new(seed).unwrap()).unwrap(),
        approle: OpenBaoAppRole::from_secret_id_file("role", Path::new("/run/secrets/secret-id"), Arc::new(fs))
            .unwrap(),
    };

    let broker = prepare(&config, &sources).await.unwrap();
    assert_eq!(broker.stores, BrokerStoreConfig::default());
    assert_eq!(broker.restore_fence.current().await.unwrap(), 1);
}
