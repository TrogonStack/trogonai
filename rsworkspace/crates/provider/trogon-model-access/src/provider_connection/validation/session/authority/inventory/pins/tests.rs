use super::super::tests::{end_bytes as end_command, start_bytes as start_command};
use buffa::Message as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use nkeys::KeyPair;
use rand_core::OsRng;
use sha2::{Digest as _, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::wire::agent;
use trogon_session_store::{SessionKey, wire};

use trogon_session_plan::{ManagedTurnPinParts, ManagedTurnPins};

use super::{
    EndCommandPins, GrantError, ModelDriverRef, PrimaryAccessPins, ReadyLaunch, RecoveredExitPins, SourceAccessPins,
    StartCommandPins, TenantAccount, TurnAccessPins, end_command_digest, launch_digest, primary_digest,
    recovered_exit_digest, source_digest, start_command_digest, turn_digest,
};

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

fn source() -> SourceAccessPins {
    SourceAccessPins {
        tenant: tenant(),
        key: key(),
        grant_id: NatsToken::new("grant-1").unwrap(),
        caller: SubjectPrincipal::from_tokens("person", "source").unwrap(),
        plan_digest: [7; 32],
    }
}

fn turn_pins() -> ManagedTurnPins {
    ManagedTurnPins::new(ManagedTurnPinParts {
        caller: SubjectPrincipal::from_tokens("person", "reader").unwrap(),
        outcome_writer: SubjectPrincipal::from_tokens("service", "writer").unwrap(),
        key: key(),
        plan_digest: [8; 32],
        execution_attempt_id: "attempt".into(),
        started_digest: [9; 32],
        turn_id: "turn-one".into(),
        user_message_id: "user-one".into(),
        assistant_message_id: "assistant-one".into(),
        prompt_text_digest: [10; 32],
    })
    .unwrap()
}

fn turn() -> TurnAccessPins {
    TurnAccessPins {
        tenant: tenant(),
        pins: turn_pins(),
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

#[test]
fn source_digest_binds_every_field_without_an_attempt() {
    let original = source();
    let baseline = source_digest(&original).unwrap();
    for change in 0..6 {
        let mut pins = original.clone();
        match change {
            0 => pins.tenant = tenant(),
            1 => pins.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap(),
            2 => pins.key = SessionKey::new(pins.key.namespace().clone(), "other").unwrap(),
            3 => pins.grant_id = NatsToken::new("grant-2").unwrap(),
            4 => pins.caller = SubjectPrincipal::from_tokens("person", "other").unwrap(),
            _ => pins.plan_digest[0] ^= 1,
        }
        assert_ne!(source_digest(&pins).unwrap(), baseline, "change {change}");
    }
}

#[test]
fn source_domain_stays_separated_from_primary() {
    let access = primary();
    let pins = source();
    assert_ne!(primary_digest(&access).unwrap(), source_digest(&pins).unwrap());
}

fn turn_parts(base: &ManagedTurnPins) -> ManagedTurnPinParts {
    ManagedTurnPinParts {
        caller: base.caller().clone(),
        outcome_writer: base.outcome_writer().clone(),
        key: base.key().clone(),
        plan_digest: *base.plan_digest(),
        execution_attempt_id: base.execution_attempt_id().into(),
        started_digest: *base.started_digest(),
        turn_id: base.turn_id().into(),
        user_message_id: base.user_message_id().into(),
        assistant_message_id: base.assistant_message_id().into(),
        prompt_text_digest: *base.prompt_text_digest(),
    }
}

#[test]
fn turn_digest_binds_tenant_and_every_managed_turn_field() {
    let original = turn();
    let baseline = turn_digest(&original).unwrap();
    let mut variants = Vec::new();

    let mut changed = original.clone();
    changed.tenant = tenant();
    variants.push(changed);

    let mut parts = turn_parts(&original.pins);
    parts.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.key = SessionKey::new(original.pins.key().namespace().clone(), "other").unwrap();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.caller = SubjectPrincipal::from_tokens("person", "other-reader").unwrap();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.outcome_writer = SubjectPrincipal::from_tokens("service", "other-writer").unwrap();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.plan_digest[0] ^= 1;
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.execution_attempt_id = "other-attempt".into();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.started_digest[0] ^= 1;
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.turn_id = "turn-two".into();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.user_message_id = "user-two".into();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.assistant_message_id = "assistant-two".into();
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    let mut parts = turn_parts(&original.pins);
    parts.prompt_text_digest[0] ^= 1;
    variants.push(TurnAccessPins {
        tenant: original.tenant.clone(),
        pins: ManagedTurnPins::new(parts).unwrap(),
    });

    for (change, pins) in variants.iter().enumerate() {
        assert_ne!(turn_digest(pins).unwrap(), baseline, "change {change}");
    }
}

#[test]
fn turn_domain_stays_separated_from_source_primary_and_launch() {
    let turn = turn();
    let source = source();
    let primary = primary();
    let launch = launch();
    let digest = turn_digest(&turn).unwrap();
    assert_ne!(digest, source_digest(&source).unwrap());
    assert_ne!(digest, primary_digest(&primary).unwrap());
    assert_ne!(digest, launch_digest(&launch).unwrap());
}

fn caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "scheduler").unwrap()
}

fn start_pins() -> StartCommandPins {
    let account = tenant();
    let session = key();
    StartCommandPins {
        tenant: account,
        attempt: "attempt".into(),
        original: start_command(session.session_id(), "attempt"),
        key: session,
        caller: caller(),
    }
}

fn end_pins() -> EndCommandPins {
    let account = tenant();
    let session = key();
    EndCommandPins {
        tenant: account,
        attempt: "attempt".into(),
        original: end_command(session.session_id(), "attempt"),
        key: session,
        caller: caller(),
    }
}

#[test]
fn start_command_digest_binds_identity_and_rejects_substitutions() {
    let original = start_pins();
    let baseline = start_command_digest(&original).unwrap();
    for change in 0..6 {
        let mut pins = original.clone();
        match change {
            0 => pins.tenant = tenant(),
            1 => {
                pins.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap();
                pins.original = start_command(pins.key.session_id(), &pins.attempt);
            }
            2 => {
                pins.key = SessionKey::new(pins.key.namespace().clone(), "other").unwrap();
                pins.original = start_command(pins.key.session_id(), &pins.attempt);
            }
            3 => {
                pins.attempt = "replacement".into();
                pins.original = start_command(pins.key.session_id(), &pins.attempt);
            }
            4 => {
                pins.caller = SubjectPrincipal::from_tokens("person", "other").unwrap();
            }
            _ => {
                let mut command = wire::StartExecutionAttempt::decode_from_slice(&pins.original).unwrap();
                command.attempt_number += 1;
                pins.original = command.encode_to_vec();
            }
        }
        assert_ne!(start_command_digest(&pins).unwrap(), baseline, "change {change}");
    }

    let mut pins = start_pins();
    pins.attempt.clear();
    assert!(matches!(start_command_digest(&pins), Err(GrantError::Denied)));
    pins = start_pins();
    pins.original.clear();
    assert!(matches!(start_command_digest(&pins), Err(GrantError::Denied)));
    pins = start_pins();
    pins.original = start_command("other-session", &pins.attempt);
    assert!(matches!(start_command_digest(&pins), Err(GrantError::Denied)));
    pins = start_pins();
    pins.original = start_command(pins.key.session_id(), "other-attempt");
    assert!(matches!(start_command_digest(&pins), Err(GrantError::Denied)));
    pins = start_pins();
    pins.original = b"not-a-protobuf".to_vec();
    assert!(matches!(start_command_digest(&pins), Err(GrantError::Denied)));
}

#[test]
fn end_command_digest_binds_identity_and_rejects_substitutions() {
    let original = end_pins();
    let baseline = end_command_digest(&original).unwrap();
    for change in 0..6 {
        let mut pins = original.clone();
        match change {
            0 => pins.tenant = tenant(),
            1 => {
                pins.key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap();
                pins.original = end_command(pins.key.session_id(), &pins.attempt);
            }
            2 => {
                pins.key = SessionKey::new(pins.key.namespace().clone(), "other").unwrap();
                pins.original = end_command(pins.key.session_id(), &pins.attempt);
            }
            3 => {
                pins.attempt = "replacement".into();
                pins.original = end_command(pins.key.session_id(), &pins.attempt);
            }
            4 => {
                pins.caller = SubjectPrincipal::from_tokens("person", "other").unwrap();
            }
            _ => {
                let mut command = wire::EndExecutionAttempt::decode_from_slice(&pins.original).unwrap();
                command.detail = Some("changed".into());
                pins.original = command.encode_to_vec();
            }
        }
        assert_ne!(end_command_digest(&pins).unwrap(), baseline, "change {change}");
    }

    let mut pins = end_pins();
    pins.attempt.clear();
    assert!(matches!(end_command_digest(&pins), Err(GrantError::Denied)));
    pins = end_pins();
    pins.original = end_command(pins.key.session_id(), "other-attempt");
    assert!(matches!(end_command_digest(&pins), Err(GrantError::Denied)));
}

#[test]
fn start_and_end_command_domains_stay_separated() {
    let start = start_pins();
    let end = end_pins();
    assert_ne!(start_command_digest(&start).unwrap(), end_command_digest(&end).unwrap());
}

#[test]
fn recovered_exit_digest_binds_end_and_start_and_stays_domain_separated() {
    let end = end_pins();
    let recovered = RecoveredExitPins {
        end: end.clone(),
        start_digest: [7; 32],
    };
    let baseline = recovered_exit_digest(&recovered).unwrap();
    assert_ne!(baseline, end_command_digest(&end).unwrap());

    let mut changed_end = recovered.clone();
    let mut command = wire::EndExecutionAttempt::decode_from_slice(&changed_end.end.original).unwrap();
    command.detail = Some("changed".into());
    changed_end.end.original = command.encode_to_vec();
    assert_ne!(recovered_exit_digest(&changed_end).unwrap(), baseline);

    let mut changed_start = recovered.clone();
    changed_start.start_digest[0] ^= 1;
    assert_ne!(recovered_exit_digest(&changed_start).unwrap(), baseline);

    let mut denied = recovered;
    denied.end.original = start_command(denied.end.key.session_id(), &denied.end.attempt);
    assert!(matches!(recovered_exit_digest(&denied), Err(GrantError::Denied)));
}

#[test]
fn command_approvals_reject_wrong_phase_and_incomplete_commands() {
    let mut start = start_pins();
    let mut end = end_pins();
    std::mem::swap(&mut start.original, &mut end.original);
    assert!(matches!(start_command_digest(&start), Err(GrantError::Denied)));
    assert!(matches!(end_command_digest(&end), Err(GrantError::Denied)));

    let mut start = start_pins();
    let mut command = wire::StartExecutionAttempt::decode_from_slice(&start.original).unwrap();
    command.authenticated_remote_subject = None;
    start.original = command.encode_to_vec();
    assert!(matches!(start_command_digest(&start), Err(GrantError::Denied)));

    let mut end = end_pins();
    let mut command = wire::EndExecutionAttempt::decode_from_slice(&end.original).unwrap();
    command.outcome = wire::AttemptOutcome::ATTEMPT_OUTCOME_UNSPECIFIED.into();
    end.original = command.encode_to_vec();
    assert!(matches!(end_command_digest(&end), Err(GrantError::Denied)));
}

#[test]
fn command_approvals_reject_duplicate_fields_before_decoding() {
    let mut start = start_pins();
    start.original.extend_from_within(..);
    assert!(matches!(start_command_digest(&start), Err(GrantError::Denied)));
}
