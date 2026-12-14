use buffa::{EnumValue, Message, MessageField};
use trogon_decider::testing::TestCase;
use trogon_decider::{Decider, WritePrecondition};
use trogonai_proto::agents::agents::v1alpha1::{Digest, ModelVersionRef};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::commands::domain::{
    CredentialBindingId, ProviderConnectionId, ProviderSubject, ProviderValidationEvidence, Sha256Digest,
    TrustedProviderValidationReceipt, VerifiedProviderValidation,
};
use super::commands::{
    ActivateProviderConnection, ActivateProviderConnectionError, EvolveError, ProviderConnectionState,
    ProviderConnectionValidationError, RegisterProviderConnection, RegisterProviderConnectionError,
    RevokeProviderConnection, RevokeProviderConnectionError, evolve,
};

mod credential_release_tests;

fn digest_for(bytes: &[u8]) -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(bytes).as_bytes().to_vec(),
    }
}

fn configuration() -> v1alpha1::ProviderConnectionConfiguration {
    let catalog_pin = v1alpha1::CatalogModelPin {
        version_ref: MessageField::some(ModelVersionRef {
            model_id: "gpt-4.1".to_owned(),
            version: "1".to_owned(),
        }),
        definition_digest: MessageField::some(digest_for(b"catalog definition")),
    };
    let model = v1alpha1::ProviderModelOffering {
        identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
            value: "gpt-4.1".to_owned(),
        }),
        catalog_pin: MessageField::some(catalog_pin),
        provider_revision: None,
    };
    v1alpha1::ProviderConnectionConfiguration {
        parent: MessageField::some(NodeId {
            value: "node_1".to_owned(),
        }),
        provider: MessageField::some(v1alpha1::ProviderId {
            value: "openai".to_owned(),
        }),
        endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
            endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                v1alpha1::NetworkEndpoint {
                    base_url: "https://api.openai.com/v1".to_owned(),
                },
            ))),
        }),
        access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
        allowed_models: vec![model],
        supported_protocols: vec![EnumValue::from(v1alpha1::ProviderProtocol::OpenaiChatCompletions)],
        provider_subject: MessageField::some(v1alpha1::ProviderSubjectFingerprint {
            value: "provider-subject-1".to_owned(),
        }),
        open_ai_output_limit_field: None,
        contract_version: "1".to_owned(),
    }
}

fn binding_configuration() -> v1alpha1::CredentialBindingConfiguration {
    v1alpha1::CredentialBindingConfiguration {
        contract_version: "1".to_owned(),
        authentication: Some(
            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                v1alpha1::StoredApiKeyAuthentication {
                    secret_ref: MessageField::some(v1alpha1::SecretRef {
                        value: "secret://providers/openai/binding-1".to_owned(),
                    }),
                    authorization: EnumValue::from(v1alpha1::AuthorizationScheme::BearerToken),
                },
            )),
        ),
    }
}

fn binding() -> v1alpha1::CredentialBinding {
    let configuration = binding_configuration();
    let configuration_bytes = configuration.encode_to_vec();
    v1alpha1::CredentialBinding {
        id: MessageField::some(v1alpha1::CredentialBindingId {
            value: "binding-1".to_owned(),
        }),
        configuration: MessageField::some(configuration),
        configuration_digest: MessageField::some(digest_for(&configuration_bytes)),
        configuration_bytes,
    }
}

pub(super) fn registration() -> v1alpha1::ProviderConnectionRegistration {
    registration_with_configuration(configuration())
}

fn registration_with_configuration(
    configuration: v1alpha1::ProviderConnectionConfiguration,
) -> v1alpha1::ProviderConnectionRegistration {
    let configuration_bytes = configuration.encode_to_vec();
    v1alpha1::ProviderConnectionRegistration {
        id: MessageField::some(v1alpha1::ProviderConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration: MessageField::some(configuration),
        configuration_digest: MessageField::some(digest_for(&configuration_bytes)),
        initial_binding: MessageField::some(binding()),
        profile: MessageField::some(v1alpha1::ProviderConnectionProfile {
            display_name: Some("OpenAI".to_owned()),
            description: Some("Production".to_owned()),
        }),
        routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
            preference: 0,
            eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
        }),
        configuration_bytes,
    }
}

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
    ActivateProviderConnection::from_trusted_receipt(connection_id(), receipt_for(registration))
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
fn activation_requires_verified_evidence_for_the_exact_pending_state() {
    let registration = registration();

    let mut wrong_configuration = receipt_for(&registration);
    wrong_configuration.evidence.configuration_digest = Sha256Digest::of(b"other configuration");
    let command = ActivateProviderConnection::from_trusted_receipt(connection_id(), wrong_configuration)
        .expect("receipt has valid shape");
    TestCase::<ActivateProviderConnection>::new()
        .given([registered_event(&registration)])
        .when(command)
        .then_error(ActivateProviderConnectionError::ValidationConfigurationMismatch);

    let mut wrong_subject = receipt_for(&registration);
    wrong_subject.evidence.provider_subject = Some(ProviderSubject::parse("another-subject").expect("nonempty"));
    let command = ActivateProviderConnection::from_trusted_receipt(connection_id(), wrong_subject)
        .expect("receipt has valid shape");
    TestCase::<ActivateProviderConnection>::new()
        .given([registered_event(&registration)])
        .when(command)
        .then_error(ActivateProviderConnectionError::ProviderSubjectMismatch);

    let mut wrong_binding = receipt_for(&registration);
    wrong_binding.evidence.binding_id = CredentialBindingId::parse("another-binding").expect("nonempty");
    let command = ActivateProviderConnection::from_trusted_receipt(connection_id(), wrong_binding)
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
        let command = ActivateProviderConnection::from_trusted_receipt(connection_id(), receipt)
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
    let replay = evolve(ProviderConnectionState::default().into(), &registered_event(&invalid));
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
fn replay_rejects_invalid_events_and_unknown_variants() {
    let registration = registration();
    let registered = registered_event(&registration);
    let state = evolve(ProviderConnectionState::default().into(), &registered).expect("registration event replays");
    let error = evolve(state, &registered).expect_err("registration cannot replay twice");
    assert_eq!(error, EvolveError::AlreadyRegistered);

    let error = evolve(
        ProviderConnectionState::default().into(),
        &v1alpha1::ProviderConnectionEvent::default(),
    )
    .expect_err("empty event is rejected");
    assert_eq!(error, EvolveError::MissingEvent);

    let error = evolve(
        ProviderConnectionState::default().into(),
        &activated_event(&registration),
    )
    .expect_err("activation before registration is rejected");
    assert_eq!(error, EvolveError::EventBeforeRegistration);

    let state = evolve(ProviderConnectionState::default().into(), &registered).expect("registration event replays");
    let mut wrong_binding = activated_event(&registration);
    if let Some(v1alpha1::provider_connection_event::Event::Activated(activated)) = wrong_binding.event.as_mut() {
        activated.binding_id = MessageField::some(v1alpha1::CredentialBindingId {
            value: "another-binding".to_owned(),
        });
    }
    let error = evolve(state, &wrong_binding).expect_err("activation must name the pending binding");
    assert_eq!(error, EvolveError::BindingNotPending);

    let state = evolve(ProviderConnectionState::default().into(), &registered).expect("registration event replays");
    let unsupported = v1alpha1::ProviderConnectionEvent {
        event: Some(v1alpha1::provider_connection_event::Event::ProfileSet(Box::default())),
    };
    let error = evolve(state, &unsupported).expect_err("unimplemented events are rejected");
    assert_eq!(error, EvolveError::UnsupportedEvent);
}

#[test]
fn activation_and_revocation_are_terminal_after_revocation() {
    let registration = registration();
    let history = vec![
        registered_event(&registration),
        activated_event(&registration),
        revoked_event(&registration),
    ];

    TestCase::<ActivateProviderConnection>::new()
        .given(history.clone())
        .when(activation_for(&registration))
        .then_error(ActivateProviderConnectionError::Revoked);

    TestCase::<RevokeProviderConnection>::new()
        .given(history)
        .when(RevokeProviderConnection::new(connection_id()))
        .then_error(RevokeProviderConnectionError::Revoked);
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
