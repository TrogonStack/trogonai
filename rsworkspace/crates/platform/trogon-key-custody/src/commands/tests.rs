use buffa::MessageField;
use trogon_decider::{Decider, DecisionError};
use trogon_decider_testing::evaluate_decision;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use super::*;
use crate::event_codec::{KEY_BACKEND_EVENT_TYPE, KeyBackendEvent};
use crate::state::{KeyBackendTerminalReason, KeyCustodyState};
use crate::test_support::{
    binding_validation, connected_validation, failed_validation, openbao_locator, platform_configuration,
    tenant_configuration,
};

fn decide<C>(state: KeyCustodyState, command: &C) -> Result<KeyCustodyState, KeyCustodyDecideError>
where
    C: Decider<State = KeyCustodyState, Event = KeyBackendEvent, DecideError = KeyCustodyDecideError>,
{
    evaluate_decision(state, command)
        .map(|(state, _events)| state)
        .map_err(|error| match error {
            DecisionError::Terminal { reason, .. } => panic!("unexpected terminal reason: {reason:?}"),
            DecisionError::Rejected(error) => error,
            DecisionError::Evolve(error) => panic!("unexpected evolve failure: {error}"),
        })
}

fn registered() -> KeyCustodyState {
    let command =
        RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("valid registration");
    decide(KeyCustodyState::default(), &command).expect("registration succeeds")
}

fn active() -> KeyCustodyState {
    let command = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("valid validation");
    decide(registered(), &command).expect("validation succeeds")
}

#[test]
fn registration_starts_pending_enabled_and_revision_one() {
    let state = registered();
    let registration = state.registration().expect("registered");
    assert_eq!(registration.lifecycle, pb::KeyBackendLifecycle::PendingValidation);
    assert_eq!(registration.admission, pb::KeyBackendAdmission::Enabled);
    assert_eq!(registration.revision.value, 1);
    assert_eq!(registration.tenant(), Some("tenant-a"));
}

#[test]
fn registration_identity_cannot_be_reused() {
    let command =
        RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("valid registration");
    assert_eq!(
        decide(registered(), &command),
        Err(KeyCustodyDecideError::AlreadyExists)
    );
}

#[test]
fn connected_validation_activates() {
    let state = active();
    assert_eq!(
        state.registration().expect("registered").lifecycle,
        pb::KeyBackendLifecycle::Active
    );
}

#[test]
fn validating_an_active_backend_is_a_command_rejection() {
    let command = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("valid validation");
    assert_eq!(
        evaluate_decision(active(), &command),
        Err(DecisionError::Rejected(KeyCustodyDecideError::NotPending))
    );
}

#[test]
fn failed_validation_keeps_pending() {
    let command = ValidateKeyBackendCommand::new("backend-1", failed_validation(1)).expect("valid validation");
    let state = decide(registered(), &command).expect("failure is recorded");
    let registration = state.registration().expect("registered");
    assert_eq!(registration.lifecycle, pb::KeyBackendLifecycle::PendingValidation);
    assert!(matches!(
        registration.health.as_ref().and_then(|health| health.status.as_ref()),
        Some(pb::key_backend_health::Status::Failed(_))
    ));
}

#[test]
fn validation_must_cover_the_current_revision() {
    let command = ValidateKeyBackendCommand::new("backend-1", connected_validation(2)).expect("valid validation");
    assert_eq!(
        decide(registered(), &command),
        Err(KeyCustodyDecideError::RevisionMismatch {
            validation: 2,
            current: 1
        })
    );
}

#[test]
fn pause_requires_an_active_registration() {
    let command = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    assert_eq!(decide(registered(), &command), Err(KeyCustodyDecideError::NotActive));
}

#[test]
fn pause_then_resume_restores_admission() {
    let pause = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    let paused = decide(active(), &pause).expect("pause succeeds");
    assert_eq!(
        paused.registration().expect("registered").admission,
        pb::KeyBackendAdmission::Paused
    );
    assert_eq!(
        decide(paused.clone(), &pause),
        Err(KeyCustodyDecideError::AlreadyPaused)
    );

    let resume = ResumeKeyBackendCommand::new("backend-1", connected_validation(1)).expect("valid resume");
    let resumed = decide(paused, &resume).expect("resume succeeds");
    assert_eq!(
        resumed.registration().expect("registered").admission,
        pb::KeyBackendAdmission::Enabled
    );
}

#[test]
fn failed_resume_stays_paused() {
    let pause = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    let paused = decide(active(), &pause).expect("pause succeeds");
    let resume = ResumeKeyBackendCommand::new("backend-1", failed_validation(1)).expect("valid resume");
    let still_paused = decide(paused, &resume).expect("failed resume is recorded");
    assert_eq!(
        still_paused.registration().expect("registered").admission,
        pb::KeyBackendAdmission::Paused
    );
}

#[test]
fn retired_is_terminal() {
    let retire = RetireKeyBackendCommand::new("backend-1").expect("valid retire");
    let state = active();
    assert!(trogon_decider_testing::terminal_reason(&state).is_none());
    let retired = decide(state, &retire).expect("retire succeeds");
    assert_eq!(
        trogon_decider_testing::terminal_reason(&retired),
        Some(KeyBackendTerminalReason::Retired)
    );
    assert_eq!(
        retired.registration().expect("registered").lifecycle,
        pb::KeyBackendLifecycle::Retired
    );
    let pause = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    assert!(matches!(
        evaluate_decision(retired, &pause),
        Err(DecisionError::Terminal {
            reason: KeyBackendTerminalReason::Retired,
            ..
        })
    ));
}

fn bind_command(key_ref: &str) -> BindExternalKeyCommand {
    BindExternalKeyCommand::new(
        "backend-1",
        key_ref,
        "purpose-1",
        &openbao_locator(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("valid bind")
}

#[test]
fn bind_records_the_binding_without_the_locator() {
    let state = decide(active(), &bind_command("key-ref-1")).expect("bind succeeds");
    let binding = state.binding("key-ref-1").expect("bound");
    assert_eq!(binding.purpose.value, "purpose-1");
    assert_eq!(binding.required_capabilities, vec![pb::KeyCapability::EnvelopeWrapping]);

    let event = KeyBackendEvent::from_event(pb::key_backend_event::Event::ExternalKeyBound(Box::new(
        pb::ExternalKeyBound {
            key_backend_id: MessageField::some(pb::KeyBackendId {
                value: "backend-1".to_string(),
            }),
            key_ref: MessageField::some(pb::KeyRef {
                value: "key-ref-1".to_string(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: "purpose-1".to_string(),
            }),
            required_capabilities: vec![pb::KeyCapability::EnvelopeWrapping.into()],
            validation: MessageField::some(binding_validation()),
        },
    )));
    let encoded = trogon_decider::EventEncode::encode(&event).expect("encodes");
    assert!(!String::from_utf8_lossy(&encoded).contains("customer-key"));
    assert_eq!(
        trogon_decider::EventType::event_type(&event).expect("type"),
        KEY_BACKEND_EVENT_TYPE
    );
}

#[test]
fn bind_rejects_duplicate_key_ref_and_platform_owner() {
    let bound = decide(active(), &bind_command("key-ref-1")).expect("bind succeeds");
    assert_eq!(
        decide(bound, &bind_command("key-ref-1")),
        Err(KeyCustodyDecideError::KeyRefAlreadyBound)
    );

    let platform = RegisterKeyBackendCommand::new("backend-2", platform_configuration()).expect("valid registration");
    let platform_state = decide(KeyCustodyState::default(), &platform).expect("platform registration succeeds");
    let validate = ValidateKeyBackendCommand::new("backend-2", connected_validation(1)).expect("valid validation");
    let platform_active = decide(platform_state, &validate).expect("validation succeeds");
    let bind = BindExternalKeyCommand::new(
        "backend-2",
        "key-ref-2",
        "purpose-1",
        &openbao_locator(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("valid bind");
    assert_eq!(
        decide(platform_active, &bind),
        Err(KeyCustodyDecideError::PlatformOwnedBindingUnsupported)
    );
}

#[test]
fn event_codec_skips_foreign_types() {
    let decoded = <KeyBackendEvent as trogon_decider::EventDecode>::decode(trogon_decider::EventData::new(
        "foreign.event.v1",
        b"{}",
    ))
    .expect("decode");
    assert_eq!(decoded, None);
}

#[test]
fn malformed_key_commands_fail_before_dispatch() {
    let mut config = tenant_configuration("tenant-a");
    config.access = MessageField::none();
    assert_eq!(
        RegisterKeyBackendCommand::new("backend-1", config).unwrap_err(),
        KeyCustodyInputError("configuration.access")
    );
    let mut missing = connected_validation(1);
    missing.observation = MessageField::none();
    assert_eq!(
        ValidateKeyBackendCommand::new("backend-1", missing).unwrap_err(),
        KeyCustodyInputError("validation.observation")
    );
    let mut missing = connected_validation(1);
    missing.receipt = MessageField::none();
    assert_eq!(
        ResumeKeyBackendCommand::new("backend-1", missing).unwrap_err(),
        KeyCustodyInputError("validation.receipt")
    );
    assert_eq!(
        BindExternalKeyCommand::new(
            "backend-1",
            "key-ref-1",
            "purpose-1",
            &openbao_locator(),
            vec![pb::KeyCapability::Unspecified],
            binding_validation(),
        )
        .unwrap_err(),
        KeyCustodyInputError("required_capabilities")
    );
}
