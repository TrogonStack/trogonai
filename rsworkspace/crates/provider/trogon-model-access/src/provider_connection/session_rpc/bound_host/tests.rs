use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

use ed25519_dalek::SigningKey;
use nkeys::KeyPair;
use rand_core::OsRng;
use trogon_nats::NatsToken;
use trogon_secrets_client::TenantAccount;
use trogon_session_store::SessionKey;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{ContentHash, ProviderId};
use trogonai_harness_wasmtime_host::{HostProviderLease, LeaseGeneration, ProviderLeaseBinding};

use super::super::{
    super::{
        settings_rpc::SettingsError,
        validation::session::{ApprovedLaunch, ReadyLaunch},
    },
    BoundHost,
};

fn lease() -> HostProviderLease {
    HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        None,
    ))
}

fn launch(product: [u8; 32], attempt: &str) -> ReadyLaunch {
    let supervisor = SigningKey::generate(&mut OsRng);
    let confirmation = SigningKey::generate(&mut OsRng);
    ReadyLaunch {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap(),
        attempt: attempt.into(),
        execution_subject: "supervisor".into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: product,
        adapter_artifact_digest: [5; 32],
        supervisor_key: supervisor.verifying_key(),
        confirmation_key: confirmation.verifying_key(),
    }
}

fn bind(bytes: &[u8], approval: &ApprovedLaunch) -> Result<BoundHost, SettingsError> {
    BoundHost::from_approved_release(
        bytes,
        approval,
        lease(),
        Arc::new(FixedClock::new()),
        WorkspaceRoot::new("/workspace").unwrap(),
    )
}

fn approve(bytes: &[u8]) -> (watch::Sender<bool>, ApprovedLaunch) {
    let (owner, live) = watch::channel(true);
    let approval = ApprovedLaunch {
        launch: launch(*ContentHash::of(bytes).as_bytes(), "attempt"),
        live,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    (owner, approval)
}

#[test]
fn refuses_invalid_component_even_with_an_approved_digest() {
    let bytes = b"not a component";
    let (_owner, approval) = approve(bytes);
    assert!(matches!(bind(bytes, &approval), Err(SettingsError::Policy)));
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest"]
async fn only_the_live_approved_guest_can_be_installed() {
    let path = crate::guest_artifacts::required_component("trogonai-durable-bound-embed.wasm");
    let bytes = std::fs::read(path).unwrap();
    let (owner, approval) = approve(&bytes);
    let release = super::ManagedRelease {
        bytes: Arc::from(bytes.as_slice()),
        lease: lease(),
        clock: Arc::new(FixedClock::new()),
        root: WorkspaceRoot::new("/workspace").unwrap(),
    };
    let bound = release.install(approval.clone()).await.unwrap();
    assert_eq!(
        bound.component.digest().as_bytes(),
        &approval.launch.product_artifact_digest
    );

    let mut wrong = approval.clone();
    wrong.launch.product_artifact_digest[0] ^= 1;
    assert!(matches!(bind(&bytes, &wrong), Err(SettingsError::Policy)));
    let mut missing = approval.clone();
    missing.launch.attempt.clear();
    assert!(matches!(bind(&bytes, &missing), Err(SettingsError::Policy)));
    let mut expired = approval.clone();
    expired.deadline = Instant::now();
    assert!(matches!(bind(&bytes, &expired), Err(SettingsError::Policy)));
    owner.send(false).unwrap();
    assert!(matches!(bind(&bytes, &approval), Err(SettingsError::Policy)));
}
