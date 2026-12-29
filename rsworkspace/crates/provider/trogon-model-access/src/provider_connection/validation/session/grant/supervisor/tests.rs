use async_nats::jetstream::object_store::Config;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signer, SigningKey};
use nkeys::KeyPair;
use rand_core::OsRng;
use trogon_aauth_verify::jwk_thumbprint;
use trogon_nats::{NatsToken, jetstream::ClaimBucket, test_support::JetStreamTestServer};
use trogon_session_store::SessionKey;

use super::super::super::{TenantAccount, ready_evidence_object_name};
use super::*;

#[test]
fn relay_signer_has_the_ready_confirmation_thumbprint_for_one_attempt() {
    let (attempt, relay) = AttemptConfirmationKey::generate_with_relay_key().unwrap();
    let ready = serde_json::json!({
        "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(attempt.public_key().as_bytes())
    });
    assert_eq!(&ready, relay.public_jwk());
    assert_eq!(jwk_thumbprint(&ready).unwrap(), relay.key_id());
    let (other_attempt, other_relay) = AttemptConfirmationKey::generate_with_relay_key().unwrap();
    assert_ne!(other_attempt.public_key(), attempt.public_key());
    assert_ne!(other_relay.key_id(), relay.key_id());
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn configuration() -> ReadyConfiguration<'static> {
    ReadyConfiguration {
        plan_digest: &[6; 32],
        extension_id: "runtime",
        version: "1",
        definition_digest: &[7; 32],
        configuration_digest: &[8; 32],
        effective_runtime_digest: &[9; 32],
    }
}

fn launch_for(confirmation: &AttemptConfirmationKey, supervisor: &SigningKey) -> ReadyLaunch {
    ReadyLaunch {
        tenant: tenant(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap(),
        attempt: "attempt".into(),
        execution_subject: "supervisor".into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: [4; 32],
        adapter_artifact_digest: [5; 32],
        supervisor_key: supervisor.verifying_key(),
        confirmation_key: confirmation.public_key(),
    }
}

async fn prepared_supervisor() -> (SupervisorReady, ReadyLaunch, SigningKey, JetStreamTestServer) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_object_store(Config {
        bucket: "READY".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let confirmation = AttemptConfirmationKey::generate().unwrap();
    let supervisor = SigningKey::generate(&mut OsRng);
    let launch = launch_for(&confirmation, &supervisor);
    let publisher = JetStreamReadyEvidencePublisher::bind(
        &js,
        ClaimBucket::new("READY").unwrap(),
        launch.tenant.clone(),
        launch.key.namespace().clone(),
    )
    .await
    .unwrap();
    let ready = confirmation
        .prepare(launch.clone(), configuration(), publisher)
        .unwrap();
    (ready, launch, supervisor, server)
}

#[tokio::test]
async fn verify_publication_accepts_only_the_confirmed_object_for_matching_pins() {
    let (ready, launch, signer, server) = prepared_supervisor().await;
    let js = server.jetstream().await;
    assert!(matches!(
        ready
            .verify_publication(&launch, configuration(), &wire::ClaimCheck::default())
            .await,
        Err(SessionRouteError::Attestation)
    ));
    let claim = ready.publish(signer.sign(&ready.supervisor_message())).await.unwrap();
    ready
        .verify_publication(&launch, configuration(), &claim)
        .await
        .unwrap();
    ready
        .verify_publication(&launch, configuration(), &claim)
        .await
        .unwrap();

    let mut wrong_launch = launch.clone();
    wrong_launch.attempt = "other".into();
    assert!(matches!(
        ready.verify_publication(&wrong_launch, configuration(), &claim).await,
        Err(SessionRouteError::Attestation)
    ));

    let mut wrong_config = configuration();
    wrong_config.version = "2";
    assert!(matches!(
        ready.verify_publication(&launch, wrong_config, &claim).await,
        Err(SessionRouteError::Attestation)
    ));

    let stale = wire::ClaimCheck {
        storage_ref: claim.storage_ref.clone(),
        digest: wire::Digest {
            algorithm: claim.digest.algorithm.clone(),
            value: {
                let mut value = claim.digest.value.clone();
                value[0] ^= 1;
                value
            },
        }
        .into(),
    };
    assert!(matches!(
        ready.verify_publication(&launch, configuration(), &stale).await,
        Err(SessionRouteError::Attestation)
    ));

    let store = js.get_object_store("READY").await.unwrap();
    let name = ready_evidence_object_name(
        &ClaimBucket::new("READY").unwrap(),
        &launch.tenant,
        &launch.key,
        &launch.attempt,
        &claim.storage_ref,
    )
    .unwrap();
    store.put(name.as_str(), &mut b"altered".as_slice()).await.unwrap();
    assert!(matches!(
        ready.verify_publication(&launch, configuration(), &claim).await,
        Err(SessionRouteError::Attestation)
    ));
    store.delete(&name).await.unwrap();
    assert!(matches!(
        ready.verify_publication(&launch, configuration(), &claim).await,
        Err(SessionRouteError::Attestation)
    ));
}
