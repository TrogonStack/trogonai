#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use async_nats::jetstream::kv;
use nkeys::KeyPair;
use trogon_key_custody::journal_generation::{
    JournalGenerationCustody as JournalGenerationCustodyPort, JournalStore, SEALING_DATA_KEYS_BUCKET,
};
use trogon_key_custody::journal_invalidation::JournalInvalidationPublisher;
use trogon_key_custody::openbao_binding_validation::{
    OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport, StaticJwtCredential,
};
use trogon_key_custody::{
    KEY_CUSTODY_STREAM, KeyCustodyStoreConfig, KeyCustodyStores, OpenBaoTokenScope, OpenBaoTokenSource,
    StaticOpenBaoToken,
};
use trogon_key_management_openbao::{PublicEgress, SystemDnsResolver};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::{DataKeyRef, Generation, StoreName};
use trogon_std::fs::MemFs;

use super::super::{
    BrokerStartupError, NativeConnectorStartup,
    issuer_test_support::{
        authorized_owners, config_file, fixture_jwt, provision_protected_invalidations, provisioned_startup,
        read_config,
    },
};
use super::ConfiguredJournalGenerationCustody;
use crate::broker::store::{RESTORE_FENCE_BUCKET as BROKER_RESTORE_BUCKET, RestoreFence as BrokerRestoreFence};
use crate::journal_generation_custody::JournalGenerationCustodyError;
use crate::{StaticTenantOwners, TenantAccount};

async fn bind_protected_publisher(
    js: async_nats::jetstream::Context,
    journal: JournalStore,
) -> JournalInvalidationPublisher {
    JournalInvalidationPublisher::bind_with_replicas(js, journal, 1)
        .await
        .expect("bind protected Journal invalidation publisher")
}

#[tokio::test]
async fn configured_custody_binds_tenant_journal_series_publisher_and_live_admission() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let journal = JournalStore::PrimaryCompletions;
    let (startup, connector, key_custody) = provisioned_startup(authorized_owners(&tenant)).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await, journal).await;
    let fs = Arc::new(MemFs::new());
    fixture_jwt(&fs);

    let custody = startup
        .open_configured_journal_generation_custody(&tenant, journal, fs, publisher)
        .await
        .expect("configured Journal generation custody");

    assert_eq!(custody.tenant().as_str(), tenant.as_str());
    assert_eq!(custody.journal(), journal);
    assert_eq!(custody.series().tenant().as_str(), tenant.as_str());
    assert!(
        matches!(
            custody.series().store(),
            StoreName::Stream(stream) if stream.as_str() == journal.as_str()
        ),
        "issuer custody must bind the trusted journal series"
    );
    assert_eq!(
        custody.series().to_string(),
        format!("{}.{}", tenant.as_str(), journal.as_str())
    );

    // Fail closed on live admission with an empty Key Custody view: prepare
    // never invents keys and never reaches the generation registry.
    let generation = Generation::new(1).expect("generation");
    let key_ref = DataKeyRef::new(custody.series().clone(), generation);
    assert!(matches!(
        JournalGenerationCustodyPort::prepare(&custody, &key_ref).await,
        Err(JournalGenerationCustodyError::Denied | JournalGenerationCustodyError::Unavailable)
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
    let _typed: ConfiguredJournalGenerationCustody = custody;
}

#[tokio::test]
async fn configured_custody_binds_sender_recoveries_series() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let journal = JournalStore::SenderRecoveries;
    let (startup, _connector, key_custody) = provisioned_startup(authorized_owners(&tenant)).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await, journal).await;
    let fs = Arc::new(MemFs::new());
    fixture_jwt(&fs);

    let custody = startup
        .open_configured_journal_generation_custody(&tenant, journal, fs, publisher)
        .await
        .expect("configured sender-recovery Journal generation custody");

    assert_eq!(custody.journal(), journal);
    assert_eq!(
        custody.series().to_string(),
        format!("{}.{}", tenant.as_str(), journal.as_str())
    );
}

#[tokio::test]
async fn configured_custody_rejects_publisher_for_sibling_journal() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let (startup, _connector, key_custody) = provisioned_startup(authorized_owners(&tenant)).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await, JournalStore::SenderRecoveries).await;
    let fs = Arc::new(MemFs::new());
    fixture_jwt(&fs);

    assert!(matches!(
        startup
            .open_configured_journal_generation_custody(&tenant, JournalStore::PrimaryCompletions, fs, publisher)
            .await,
        Err(BrokerStartupError::JournalGenerationCustody(
            JournalGenerationCustodyError::Series
        ))
    ));
}

#[tokio::test]
async fn configured_custody_rejects_unauthorized_tenant_before_authorities() {
    let requested = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("requested tenant");
    let foreign = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("foreign tenant");
    let journal = JournalStore::PrimaryCompletions;
    let (startup, _connector, key_custody) = provisioned_startup(authorized_owners(&foreign)).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await, journal).await;
    // No JWT and no data-plane call should run: unmatched tenant fails first.
    assert!(matches!(
        startup
            .open_configured_journal_generation_custody(&requested, journal, Arc::new(MemFs::new()), publisher)
            .await,
        Err(BrokerStartupError::UnauthorizedJournalLeaseTenant)
    ));

    let (empty_startup, _connector, key_custody) = provisioned_startup(StaticTenantOwners::new()).await;
    let publisher = bind_protected_publisher(key_custody.jetstream().await, journal).await;
    assert!(matches!(
        empty_startup
            .open_configured_journal_generation_custody(&requested, journal, Arc::new(MemFs::new()), publisher)
            .await,
        Err(BrokerStartupError::UnauthorizedJournalLeaseTenant)
    ));
}

#[tokio::test]
async fn configured_custody_fails_closed_without_data_plane_settings() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let journal = JournalStore::PrimaryCompletions;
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
    let publisher = bind_protected_publisher(key_js, journal).await;
    assert!(matches!(
        startup
            .open_configured_journal_generation_custody(&tenant, journal, Arc::new(MemFs::new()), publisher)
            .await,
        Err(BrokerStartupError::MissingKeyCustodyDataPlane)
    ));
}

#[tokio::test]
async fn configured_custody_requires_a_data_plane_token_scope() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let journal = JournalStore::PrimaryCompletions;
    let (startup, _connector, key_custody) = provisioned_startup(authorized_owners(&tenant)).await;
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

    // The Journal generation factory reuses the same data-plane gate as the
    // configured envelope path: a missing JWT file fails before OpenBao calls.
    let fs = Arc::new(MemFs::new());
    let publisher = bind_protected_publisher(key_custody.jetstream().await, journal).await;
    assert!(matches!(
        startup
            .open_configured_journal_generation_custody(&tenant, journal, fs.clone(), publisher)
            .await,
        Err(BrokerStartupError::KeyCustodyWorkloadJwt(_))
    ));
    fixture_jwt(&fs);
    let publisher = bind_protected_publisher(key_custody.jetstream().await, journal).await;
    let custody = startup
        .open_configured_journal_generation_custody(&tenant, journal, fs, publisher)
        .await
        .expect("data-plane scoped custody");
    assert_eq!(custody.tenant().as_str(), tenant.as_str());
    assert_eq!(
        custody.series().to_string(),
        format!("{}.{}", tenant.as_str(), journal.as_str())
    );
}

#[test]
fn trusted_journal_series_matches_tenant_and_store() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    for journal in [JournalStore::PrimaryCompletions, JournalStore::SenderRecoveries] {
        let (custody_tenant, series) = super::trusted_journal_series(&tenant, journal).expect("series");
        assert_eq!(custody_tenant.as_str(), tenant.as_str());
        assert_eq!(series.tenant().as_str(), tenant.as_str());
        assert!(matches!(
            series.store(),
            StoreName::Stream(stream) if stream.as_str() == journal.as_str()
        ));
    }
}

#[test]
fn require_authorized_journal_tenant_uses_holding_presence() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant");
    let foreign = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("foreign");
    assert!(matches!(
        super::require_authorized_journal_tenant(&StaticTenantOwners::new(), &tenant),
        Err(BrokerStartupError::UnauthorizedJournalLeaseTenant)
    ));
    assert!(matches!(
        super::require_authorized_journal_tenant(&authorized_owners(&foreign), &tenant),
        Err(BrokerStartupError::UnauthorizedJournalLeaseTenant)
    ));
    assert!(super::require_authorized_journal_tenant(&authorized_owners(&tenant), &tenant).is_ok());
}
