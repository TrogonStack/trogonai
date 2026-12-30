#![allow(clippy::expect_used, clippy::unwrap_used)]

mod permissions_tests;

use std::convert::Infallible;

use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_key_management::test_support::InMemoryKeyManagement;
use trogon_key_management::{
    KeyAdmissionView, KeyBinding, KeyOperationError, KeyPurpose, KeyRef, KeyUseDenialReason, TenantId,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sealing::SeriesId;
use trogon_std::env::InMemoryEnv;

use super::*;
use crate::broker_token_envelope::{
    CurrentKeyError, CurrentTokenSetKey, HistoricalKey, KeyCustodyTokenSetKeySeries, TenantKeyTier, TenantKeyTierError,
    TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use crate::session_lease_startup::{SessionLeaseStartup, SessionLeaseStartupPolicy};
use crate::{AdmissionLimit, TenantAccount};

#[derive(Clone, Default)]
struct NoCurrent;

impl CurrentTokenSetKey for NoCurrent {
    async fn current_key(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Option<KeyRef>, CurrentKeyError> {
        Ok(None)
    }
}

#[derive(Clone, Default)]
struct NoHistory;

impl TokenSetKeyHistory for NoHistory {
    type Error = Infallible;

    async fn entries(&self, _tenant: &TenantId, _purpose: &KeyPurpose) -> Result<Vec<HistoricalKey>, Self::Error> {
        Ok(Vec::new())
    }
}

#[derive(Clone, Default)]
struct NoTiers;

impl TenantKeyTierSource for NoTiers {
    async fn tier(&self, _key: &KeyRef) -> Result<TenantKeyTier, TenantKeyTierError> {
        Err(TenantKeyTierError::UnknownKey)
    }
}

#[derive(Clone, Default)]
struct NoAdmission;

impl KeyAdmissionView for NoAdmission {
    async fn binding(&self, _key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("reconciliation fixture")]
struct ReconcileError;

#[derive(Clone, Copy)]
struct RejectReconciliation;

impl SessionLeaseBackendReconciliation for RejectReconciliation {
    type Error = ReconcileError;

    async fn reconcile(
        &self,
        _generation: &SessionGeneration,
    ) -> Result<tokio::sync::watch::Receiver<()>, Self::Error> {
        Err(ReconcileError)
    }
}

fn account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn series_for(tenant: &TenantAccount) -> SeriesId {
    format!("{}.SESSION_EVENTS", tenant.as_str()).parse().expect("series")
}

fn custody_for(
    tenant: &TenantAccount,
) -> SessionGenerationCustody<
    KeyCustodyTokenSetKeySeries<NoCurrent, NoHistory, NoTiers, NoAdmission>,
    InMemoryKeyManagement,
> {
    let keys = KeyCustodyTokenSetKeySeries::new(NoCurrent, NoHistory, NoTiers, NoAdmission);
    SessionGenerationCustody::new_for_test(
        keys,
        InMemoryKeyManagement::default(),
        TenantId::new(tenant.as_str()).expect("tenant id"),
        series_for(tenant),
    )
    .expect("custody")
}

fn policy_for(tenant: &TenantAccount) -> SessionLeaseStartupPolicy {
    let wire = SessionLeaseSectionWire {
        enabled: Some(true),
        tenant: Some(tenant.as_str().to_owned()),
        capacity: Some(1),
        boot_file: None,
        grants: vec![SessionLeaseGrantWire {
            service: "session-writer".to_owned(),
            operation: "seal".to_owned(),
        }],
    };
    match SessionLeaseStartup::from_wire(wire, &InMemoryEnv::new()).expect("policy") {
        SessionLeaseStartup::Enabled(policy) => policy,
        SessionLeaseStartup::Disabled => panic!("expected enabled policy"),
    }
}

#[test]
fn construction_refuses_a_public_only_boot_xkey() {
    let tenant = account();
    let public_only = XKey::from_public_key(&XKey::new().public_key()).expect("public xkey");
    assert!(matches!(
        NativeSessionLeaseIssuer::new(
            policy_for(&tenant),
            custody_for(&tenant),
            public_only,
            RejectReconciliation
        ),
        Err(NativeSessionLeaseIssuerError::Key)
    ));
}

#[test]
fn construction_refuses_a_foreign_custody_tenant() {
    let policy_tenant = account();
    let custody_tenant = account();
    assert!(matches!(
        NativeSessionLeaseIssuer::new(
            policy_for(&policy_tenant),
            custody_for(&custody_tenant),
            XKey::new(),
            RejectReconciliation,
        ),
        Err(NativeSessionLeaseIssuerError::Tenant)
    ));
}

#[tokio::test]
async fn cancelled_startup_returns_without_joining_the_lease_queue() {
    let tenant = account();
    let issuer = NativeSessionLeaseIssuer::new(
        policy_for(&tenant),
        custody_for(&tenant),
        XKey::new(),
        RejectReconciliation,
    )
    .expect("issuer");
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    issuer
        .serve(client, server.client().await, AdmissionLimit::default(), shutdown)
        .await
        .expect("cancelled startup must not fail closed");
}
