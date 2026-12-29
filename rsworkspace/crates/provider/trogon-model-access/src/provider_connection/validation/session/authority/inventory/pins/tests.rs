use ed25519_dalek::{SigningKey, VerifyingKey};
use nkeys::KeyPair;
use rand_core::OsRng;
use sha2::{Digest as _, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::wire::agent;
use trogon_session_store::SessionKey;

use super::{GrantError, ModelDriverRef, PrimaryAccessPins, ReadyLaunch, TenantAccount, launch_digest, primary_digest};

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn key() -> SessionKey {
    SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap()
}

fn launch() -> ReadyLaunch {
    let supervisor = SigningKey::generate(&mut OsRng);
    let confirmation = SigningKey::generate(&mut OsRng);
    ReadyLaunch {
        tenant: tenant(),
        key: key(),
        attempt: "attempt".into(),
        execution_subject: "supervisor".into(),
        start_digest: [1; 32],
        host_artifact_digest: [2; 32],
        supervisor_artifact_digest: [3; 32],
        product_artifact_digest: [4; 32],
        adapter_artifact_digest: [5; 32],
        supervisor_key: supervisor.verifying_key(),
        confirmation_key: confirmation.verifying_key(),
    }
}

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn driver() -> ModelDriverRef {
    ModelDriverRef {
        driver_id: Some("responses".into()),
        version: Some("1".into()),
        definition_digest: digest(b"driver").into(),
        translation_contract: agent::ConfigurationContractRef {
            message_type: "fixture.Translation".into(),
            version: "1".into(),
            definition_digest: digest(b"fixture.Translation").into(),
        }
        .into(),
    }
}

fn primary() -> PrimaryAccessPins {
    PrimaryAccessPins {
        tenant: tenant(),
        key: key(),
        attempt: "attempt".into(),
        reader: SubjectPrincipal::from_tokens("person", "fixture").unwrap(),
        audience: NatsToken::new("audience").unwrap(),
        plan_digest: [9; 32],
        model: "gpt-test".into(),
        driver: driver(),
    }
}

#[test]
fn launch_digest_binds_every_field_and_rejects_empty_or_weak_pins() {
    let original = launch();
    let baseline = launch_digest(&original).unwrap();
    for change in 0..12 {
        let mut launch = original.clone();
        match change {
            0 => launch.tenant = tenant(),
            1 => launch.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap(),
            2 => launch.key = SessionKey::new(launch.key.namespace().clone(), "other").unwrap(),
            3 => launch.attempt = "replacement".into(),
            4 => launch.execution_subject = "other".into(),
            5 => launch.start_digest[0] ^= 1,
            6 => launch.host_artifact_digest[0] ^= 1,
            7 => launch.supervisor_artifact_digest[0] ^= 1,
            8 => launch.product_artifact_digest[0] ^= 1,
            9 => launch.adapter_artifact_digest[0] ^= 1,
            10 => launch.supervisor_key = SigningKey::generate(&mut OsRng).verifying_key(),
            _ => launch.confirmation_key = SigningKey::generate(&mut OsRng).verifying_key(),
        }
        assert_ne!(launch_digest(&launch).unwrap(), baseline, "change {change}");
    }

    let mut launch = launch();
    launch.attempt.clear();
    assert!(matches!(launch_digest(&launch), Err(GrantError::Denied)));
    launch.attempt = "attempt".into();
    launch.execution_subject.clear();
    assert!(matches!(launch_digest(&launch), Err(GrantError::Denied)));
    launch.execution_subject = "supervisor".into();
    launch.confirmation_key = launch.supervisor_key;
    assert!(matches!(launch_digest(&launch), Err(GrantError::Denied)));
    launch.confirmation_key = VerifyingKey::from_bytes(&[0; 32]).unwrap();
    assert!(matches!(launch_digest(&launch), Err(GrantError::Denied)));
}

#[test]
fn primary_digest_binds_every_field_and_rejects_empty_or_incomplete_pins() {
    let original = primary();
    let baseline = primary_digest(&original).unwrap();
    for change in 0..9 {
        let mut access = original.clone();
        match change {
            0 => access.tenant = tenant(),
            1 => access.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap(),
            2 => access.key = SessionKey::new(access.key.namespace().clone(), "other").unwrap(),
            3 => access.attempt = "replacement".into(),
            4 => access.reader = SubjectPrincipal::from_tokens("person", "other").unwrap(),
            5 => access.audience = NatsToken::new("other").unwrap(),
            6 => access.plan_digest[0] ^= 1,
            7 => access.model = "other".into(),
            _ => access.driver.driver_id = Some("messages".into()),
        }
        assert_ne!(primary_digest(&access).unwrap(), baseline, "change {change}");
    }

    let mut access = primary();
    access.attempt.clear();
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
    access.attempt = "attempt".into();
    access.model.clear();
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
    access.model = "gpt-test".into();
    access.driver.driver_id = Some(String::new());
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
    access.driver.driver_id = None;
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
    access.driver = driver();
    access.driver.definition_digest.take();
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
    access.driver = driver();
    access.driver.translation_contract.take();
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
    let mut broken = driver();
    broken.definition_digest.get_or_insert_default().algorithm = "sha1".into();
    access.driver = broken;
    assert!(matches!(primary_digest(&access), Err(GrantError::Denied)));
}

#[test]
fn launch_and_primary_domains_stay_separated() {
    let launch = launch();
    let access = primary();
    assert_ne!(launch_digest(&launch).unwrap(), primary_digest(&access).unwrap());
}
