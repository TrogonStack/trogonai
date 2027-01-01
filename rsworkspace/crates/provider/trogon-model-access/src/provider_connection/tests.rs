use buffa::{EnumValue, Message, MessageField};
use trogon_decider::{Decider, Evolve, WritePrecondition};
use trogon_decider_testing::TestCase;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::Digest;
use trogonai_model_access_proto::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::commands::domain::{
    CredentialBindingId, ProviderConnectionId, ProviderSubject, ProviderValidationEvidence,
    ProviderValidationEvidenceError, Sha256Digest, TrustedProviderValidationReceipt, VerifiedProviderValidation,
};
use super::commands::{
    ActivateProviderConnection, ActivateProviderConnectionError, EvolveError, ProviderConnectionState,
    ProviderConnectionTerminalReason, ProviderConnectionValidationError, RegisterProviderConnection,
    RegisterProviderConnectionError, RevokeProviderConnection,
};

pub(super) use crate::test_registration::registration;
use crate::test_registration::{configuration, digest_for, registration_with_configuration};

mod credential_release_tests;

fn registration_with_network_url(base_url: &str) -> v1alpha1::ProviderConnectionRegistration {
    let mut configuration = configuration();
    configuration.endpoint = MessageField::some(v1alpha1::ProviderEndpoint {
        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
            v1alpha1::NetworkEndpoint {
                base_url: base_url.to_owned(),
            },
        ))),
    });
    registration_with_configuration(configuration)
}

fn connection_id() -> ProviderConnectionId {
    ProviderConnectionId::parse("connection-1").expect("valid connection id")
}

pub(super) fn registered_event(
    registration: &v1alpha1::ProviderConnectionRegistration,
) -> v1alpha1::ProviderConnectionEvent {
    v1alpha1::ProviderConnectionEvent {
        event: Some(v1alpha1::provider_connection_event::Event::Registered(Box::new(
            v1alpha1::ProviderConnectionRegistered {
                registration: MessageField::some(registration.clone()),
            },
        ))),
    }
}

pub(super) fn activated_event(
    registration: &v1alpha1::ProviderConnectionRegistration,
) -> v1alpha1::ProviderConnectionEvent {
    let binding = registration.initial_binding.as_option().expect("registration binding");
    v1alpha1::ProviderConnectionEvent {
        event: Some(v1alpha1::provider_connection_event::Event::Activated(Box::new(
            v1alpha1::ProviderConnectionActivated {
                connection_id: registration.id.clone(),
                binding_id: binding.id.clone(),
                validation: MessageField::some(v1alpha1::ProviderValidationRef {
                    validation_id: "validation-1".to_owned(),
                }),
            },
        ))),
    }
}

pub(super) fn revoked_event(
    registration: &v1alpha1::ProviderConnectionRegistration,
) -> v1alpha1::ProviderConnectionEvent {
    v1alpha1::ProviderConnectionEvent {
        event: Some(v1alpha1::provider_connection_event::Event::Revoked(Box::new(
            v1alpha1::ProviderConnectionRevoked {
                connection_id: registration.id.clone(),
            },
        ))),
    }
}

fn receipt_for(registration: &v1alpha1::ProviderConnectionRegistration) -> TrustedProviderValidationReceipt {
    let configuration = registration
        .configuration
        .as_option()
        .expect("registration configuration");
    let binding = registration.initial_binding.as_option().expect("registration binding");
    TrustedProviderValidationReceipt {
        validation_id: "validation-1".to_owned(),
        evidence: ProviderValidationEvidence {
            connection_id: ProviderConnectionId::try_from(registration.id.as_option().expect("registration id"))
                .expect("valid connection id"),
            binding_id: CredentialBindingId::try_from(binding.id.as_option().expect("binding id"))
                .expect("valid binding id"),
            configuration_digest: Sha256Digest::from_digest(
                registration
                    .configuration_digest
                    .as_option()
                    .expect("configuration digest"),
            )
            .expect("valid configuration digest"),
            binding_configuration_digest: Sha256Digest::from_digest(
                binding.configuration_digest.as_option().expect("binding digest"),
            )
            .expect("valid binding digest"),
            provider_subject: configuration
                .provider_subject
                .as_option()
                .map(|subject| ProviderSubject::try_from(subject).expect("valid provider subject")),
        },
    }
}

pub(super) fn activation_for(registration: &v1alpha1::ProviderConnectionRegistration) -> ActivateProviderConnection {
    ActivateProviderConnection::from_trusted_receipt(&connection_id(), receipt_for(registration))
        .expect("trusted receipt is valid")
}

pub(super) fn register_command(registration: &v1alpha1::ProviderConnectionRegistration) -> RegisterProviderConnection {
    RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: MessageField::some(registration.clone()),
    })
    .expect("registration is valid")
}

fn present(state: &ProviderConnectionState) -> &state_v1::ProviderConnection {
    match state.state.as_ref().expect("state is present") {
        state_v1::state::State::Present(connection) => connection,
        state_v1::state::State::Missing(_) => panic!("expected a present connection"),
    }
}

#[test]
fn register_activate_revoke_preserves_bytes_digests_and_binding_state() {
    let registration = registration();
    let registered = TestCase::<RegisterProviderConnection>::new()
        .given_no_history()
        .when(register_command(&registration))
        .then([registered_event(&registration)]);

    assert_eq!(
        &ProviderConnectionState::try_from(&registration).expect("preview registration"),
        registered.resulting_state()
    );
    assert!(trogon_decider_testing::terminal_reason(registered.resulting_state()).is_none());
    let pending = present(registered.resulting_state());
    assert_eq!(
        pending.lifecycle.as_known(),
        Some(v1alpha1::ProviderConnectionLifecycle::Pending)
    );
    assert_eq!(pending.bindings.len(), 1);
    assert_eq!(
        pending.bindings[0].lifecycle.as_known(),
        Some(v1alpha1::CredentialBindingLifecycle::Pending)
    );
    assert_eq!(pending.configuration_bytes, registration.configuration_bytes);
    assert_eq!(pending.configuration_digest, registration.configuration_digest);
    assert_eq!(
        pending.bindings[0]
            .binding
            .as_option()
            .expect("binding")
            .configuration_bytes,
        registration
            .initial_binding
            .as_option()
            .expect("initial binding")
            .configuration_bytes
    );

    let activated = TestCase::<ActivateProviderConnection>::new()
        .given(registered.history())
        .when(activation_for(&registration))
        .then([activated_event(&registration)]);

    assert!(trogon_decider_testing::terminal_reason(activated.resulting_state()).is_none());
    let active = present(activated.resulting_state());
    assert_eq!(
        active.lifecycle.as_known(),
        Some(v1alpha1::ProviderConnectionLifecycle::Active)
    );
    assert_eq!(
        active.bindings[0].lifecycle.as_known(),
        Some(v1alpha1::CredentialBindingLifecycle::Active)
    );
    assert_eq!(active.configuration_bytes, registration.configuration_bytes);

    let revoked = TestCase::<RevokeProviderConnection>::new()
        .given(activated.history())
        .when(RevokeProviderConnection::new(connection_id()))
        .then([revoked_event(&registration)]);

    assert_eq!(
        trogon_decider_testing::terminal_reason(revoked.resulting_state()),
        Some(ProviderConnectionTerminalReason::Revoked)
    );
    let revoked = present(revoked.resulting_state());
    assert_eq!(
        revoked.lifecycle.as_known(),
        Some(v1alpha1::ProviderConnectionLifecycle::Revoked)
    );
    assert!(
        revoked
            .bindings
            .iter()
            .all(|binding| binding.lifecycle.as_known() == Some(v1alpha1::CredentialBindingLifecycle::Revoked))
    );
    assert_eq!(revoked.configuration_bytes, registration.configuration_bytes);
    assert_eq!(revoked.configuration_digest, registration.configuration_digest);
}

#[test]
fn activation_rejects_evidence_for_another_connection_at_construction() {
    let receipt = receipt_for(&registration());
    let other = ProviderConnectionId::parse("connection-2").unwrap();
    assert_eq!(
        ActivateProviderConnection::from_trusted_receipt(&other, receipt),
        Err(ProviderValidationEvidenceError::ConnectionMismatch)
    );
}

#[test]
fn activation_requires_verified_evidence_for_the_exact_pending_state() {
    let registration = registration();

    let mut wrong_configuration = receipt_for(&registration);
    wrong_configuration.evidence.configuration_digest = Sha256Digest::of(b"other configuration");
    let command = ActivateProviderConnection::from_trusted_receipt(&connection_id(), wrong_configuration)
        .expect("receipt has valid shape");
    TestCase::<ActivateProviderConnection>::new()
        .given([registered_event(&registration)])
        .when(command)
        .then_error(ActivateProviderConnectionError::ValidationConfigurationMismatch);

    let mut wrong_subject = receipt_for(&registration);
    wrong_subject.evidence.provider_subject = Some(ProviderSubject::parse("another-subject").expect("nonempty"));
    let command = ActivateProviderConnection::from_trusted_receipt(&connection_id(), wrong_subject)
        .expect("receipt has valid shape");
    TestCase::<ActivateProviderConnection>::new()
        .given([registered_event(&registration)])
        .when(command)
        .then_error(ActivateProviderConnectionError::ProviderSubjectMismatch);

    let mut wrong_binding = receipt_for(&registration);
    wrong_binding.evidence.binding_id = CredentialBindingId::parse("another-binding").expect("nonempty");
    let command = ActivateProviderConnection::from_trusted_receipt(&connection_id(), wrong_binding)
        .expect("receipt has valid shape");
    TestCase::<ActivateProviderConnection>::new()
        .given([registered_event(&registration)])
        .when(command)
        .then_error(ActivateProviderConnectionError::ValidationBindingMismatch);

    let mut missing_validation_id = receipt_for(&registration);
    missing_validation_id.validation_id.clear();
    assert!(VerifiedProviderValidation::from_trusted_receipt(missing_validation_id).is_err());
}

#[test]
fn activation_requires_provider_subject_presence_to_match() {
    let with_subject = registration();
    let mut configuration = configuration();
    configuration.provider_subject = MessageField::none();
    let bytes = configuration.encode_to_vec();
    let without_subject = v1alpha1::ProviderConnectionRegistration {
        configuration: MessageField::some(configuration),
        configuration_digest: MessageField::some(digest_for(&bytes)),
        configuration_bytes: bytes,
        ..with_subject.clone()
    };

    TestCase::<ActivateProviderConnection>::new()
        .given([registered_event(&without_subject)])
        .when(activation_for(&without_subject))
        .then([activated_event(&without_subject)]);

    for (registration, subject) in [
        (&with_subject, None),
        (&without_subject, receipt_for(&with_subject).evidence.provider_subject),
    ] {
        let mut receipt = receipt_for(registration);
        receipt.evidence.provider_subject = subject;
        let command = ActivateProviderConnection::from_trusted_receipt(&connection_id(), receipt)
            .expect("receipt has valid shape");
        TestCase::<ActivateProviderConnection>::new()
            .given([registered_event(registration)])
            .when(command)
            .then_error(ActivateProviderConnectionError::ProviderSubjectMismatch);
    }
}

#[test]
fn registration_rejects_invalid_digest_and_unknown_semantic_input() {
    let mut bad_digest = registration();
    bad_digest.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: vec![0; 32],
    });
    let error = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: MessageField::some(bad_digest),
    })
    .expect_err("digest does not commit to the retained bytes");
    assert_eq!(error, ProviderConnectionValidationError::ConfigurationDigestMismatch);

    let mut unknown_scope = registration();
    let mut configuration = unknown_scope.configuration.as_option().expect("configuration").clone();
    configuration.access_scope = EnumValue::from(99);
    let configuration_bytes = configuration.encode_to_vec();
    unknown_scope.configuration = MessageField::some(configuration);
    unknown_scope.configuration_bytes = configuration_bytes.clone();
    unknown_scope.configuration_digest = MessageField::some(digest_for(&configuration_bytes));
    let error = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: MessageField::some(unknown_scope),
    })
    .expect_err("unknown access scope is rejected");
    assert_eq!(
        error,
        ProviderConnectionValidationError::InvalidAccessScope { value: 99 }
    );
}

#[test]
fn registration_and_replay_require_a_credential_free_network_authority() {
    let invalid = registration_with_network_url("https://@api.example.com/v1");
    let command = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: MessageField::some(invalid.clone()),
    });
    assert_eq!(
        command.err(),
        Some(ProviderConnectionValidationError::InvalidNetworkEndpoint),
        "registration rejects an empty user-info delimiter"
    );
    assert_eq!(
        ProviderConnectionState::try_from(&invalid).err(),
        Some(ProviderConnectionValidationError::InvalidNetworkEndpoint),
        "registration preview validates the same network authority"
    );
    let replay = ProviderConnectionState::default().evolve(&registered_event(&invalid));
    assert_eq!(
        replay.err(),
        Some(EvolveError::InvalidContract(
            ProviderConnectionValidationError::InvalidNetworkEndpoint
        )),
        "replay rejects an empty user-info delimiter"
    );

    let valid = registration_with_network_url("https://api.example.com/v1/@models/");
    let registered = TestCase::<RegisterProviderConnection>::new()
        .given_no_history()
        .when(register_command(&valid))
        .then([registered_event(&valid)]);
    assert_eq!(
        present(registered.resulting_state()).configuration_bytes,
        valid.configuration_bytes
    );
}

#[test]
fn registration_rejects_unknown_fields_in_retained_configuration_bytes() {
    let mut connection = registration();
    connection.configuration_bytes.extend([0xa0, 0x06, 1]);
    connection.configuration_digest = MessageField::some(digest_for(&connection.configuration_bytes));
    assert!(matches!(
        RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
            registration: MessageField::some(connection),
        }),
        Err(ProviderConnectionValidationError::InvalidConfigurationWire(_))
    ));

    let mut connection = registration();
    let mut binding = connection.initial_binding.take().expect("registration binding");
    binding.configuration_bytes.extend([0xa0, 0x06, 1]);
    binding.configuration_digest = MessageField::some(digest_for(&binding.configuration_bytes));
    connection.initial_binding = MessageField::some(binding);
    assert!(matches!(
        RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
            registration: MessageField::some(connection),
        }),
        Err(ProviderConnectionValidationError::InvalidBindingConfigurationWire(_))
    ));
}

#[test]
fn restore_rejects_an_absent_state_or_a_pending_connection_without_its_binding() {
    assert_eq!(
        ProviderConnectionState::try_from(state_v1::State::default()),
        Err(ProviderConnectionValidationError::MissingState)
    );
    let mut wire: state_v1::State = ProviderConnectionState::default()
        .evolve(&registered_event(&registration()))
        .expect("registration event replays")
        .into();
    let Some(state_v1::state::State::Present(connection)) = wire.state.as_mut() else {
        panic!("registration must create a connection");
    };
    connection.bindings.clear();
    assert_eq!(
        ProviderConnectionState::try_from(wire),
        Err(ProviderConnectionValidationError::MissingBindings)
    );
}

#[test]
fn replay_rejects_invalid_events_and_unknown_variants() {
    let registration = registration();
    let registered = registered_event(&registration);
    let state = ProviderConnectionState::default()
        .evolve(&registered)
        .expect("registration event replays");
    let error = state.evolve(&registered).expect_err("registration cannot replay twice");
    assert_eq!(error, EvolveError::AlreadyRegistered);

    let error = ProviderConnectionState::default()
        .evolve(&v1alpha1::ProviderConnectionEvent::default())
        .expect_err("empty event is rejected");
    assert_eq!(error, EvolveError::MissingEvent);

    let error = ProviderConnectionState::default()
        .evolve(&activated_event(&registration))
        .expect_err("activation before registration is rejected");
    assert_eq!(error, EvolveError::EventBeforeRegistration);

    let state = ProviderConnectionState::default()
        .evolve(&registered)
        .expect("registration event replays");
    let mut wrong_binding = activated_event(&registration);
    if let Some(v1alpha1::provider_connection_event::Event::Activated(activated)) = wrong_binding.event.as_mut() {
        activated.binding_id = MessageField::some(v1alpha1::CredentialBindingId {
            value: "another-binding".to_owned(),
        });
    }
    let error = state
        .evolve(&wrong_binding)
        .expect_err("activation must name the pending binding");
    assert_eq!(error, EvolveError::BindingNotPending);

    let state = ProviderConnectionState::default()
        .evolve(&registered)
        .expect("registration event replays");
    let unsupported = v1alpha1::ProviderConnectionEvent {
        event: Some(v1alpha1::provider_connection_event::Event::ProfileSet(Box::default())),
    };
    let error = state
        .evolve(&unsupported)
        .expect_err("unimplemented events are rejected");
    assert_eq!(error, EvolveError::UnsupportedEvent);
}

#[test]
fn all_commands_report_the_existing_revocation() {
    let registration = registration();
    let history = vec![
        registered_event(&registration),
        activated_event(&registration),
        revoked_event(&registration),
    ];

    TestCase::<RegisterProviderConnection>::new()
        .given(history.clone())
        .when(register_command(&registration))
        .then_terminal(ProviderConnectionTerminalReason::Revoked);

    TestCase::<ActivateProviderConnection>::new()
        .given(history.clone())
        .when(activation_for(&registration))
        .then_terminal(ProviderConnectionTerminalReason::Revoked);

    TestCase::<RevokeProviderConnection>::new()
        .given(history)
        .when(RevokeProviderConnection::new(connection_id()))
        .then_terminal(ProviderConnectionTerminalReason::Revoked);
}

#[test]
fn write_preconditions_match_the_connection_stream_contract() {
    assert_eq!(
        RegisterProviderConnection::WRITE_PRECONDITION,
        WritePrecondition::NoStream
    );
    assert_eq!(
        ActivateProviderConnection::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );
    assert_eq!(
        RevokeProviderConnection::WRITE_PRECONDITION,
        WritePrecondition::StreamUnchanged
    );
}

#[test]
fn register_reports_already_registered_on_an_existing_stream() {
    let registration = registration();
    TestCase::<RegisterProviderConnection>::new()
        .given([registered_event(&registration)])
        .when(register_command(&registration))
        .then_error(RegisterProviderConnectionError::AlreadyRegistered);
}
