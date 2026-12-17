use buffa::{EnumValue, Message, MessageField};
use nkeys::KeyPair;
use trogon_decider::Evolve;
use trogon_nats::test_support::JetStreamTestServer;

use super::ProviderValidationReceiptError as Error;
use super::*;
use crate::provider_connection::tests::{registered_event, registration, revoked_event};

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn state_with_subject(subject: Option<&str>) -> (v1alpha1::ProviderConnectionRegistration, ProviderConnectionState) {
    let mut registration = registration();
    let mut configuration = registration.configuration.as_option().unwrap().clone();
    configuration.supported_protocols = vec![EnumValue::from(v1alpha1::ProviderProtocol::OpenaiResponses)];
    configuration.provider_subject = subject.map_or_else(MessageField::none, |value| {
        MessageField::some(v1alpha1::ProviderSubjectFingerprint { value: value.into() })
    });
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
    });
    registration.configuration = MessageField::some(configuration);
    let state = ProviderConnectionState::default()
        .evolve(&registered_event(&registration))
        .unwrap();
    (registration, state)
}

fn record_for(
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
    issued_at: u64,
) -> ReceiptRecord {
    let binding = registration.initial_binding.as_option().unwrap();
    let configuration = registration.configuration.as_option().unwrap();
    let v1alpha1::provider_endpoint::Endpoint::Network(endpoint) =
        configuration.endpoint.as_option().unwrap().endpoint.as_ref().unwrap()
    else {
        panic!("expected a network endpoint");
    };
    let offering = &configuration.allowed_models[0];
    let catalog_pin = offering.catalog_pin.as_option().unwrap();
    let definition = catalog_pin.definition_digest.as_option().unwrap();
    let version = catalog_pin.version_ref.as_option().unwrap();
    ReceiptRecord {
        kind: ValidationKind::OpenaiResponsesBearerActivationV1,
        command_id: None,
        tenant: tenant.as_str().to_owned(),
        revision: revision.as_u64(),
        connection_id: registration.id.as_option().unwrap().value.clone(),
        binding_id: binding.id.as_option().unwrap().value.clone(),
        configuration_sha256: hex::encode(registration.configuration_digest.as_option().unwrap().value.as_slice()),
        binding_configuration_sha256: hex::encode(binding.configuration_digest.as_option().unwrap().value.as_slice()),
        base_url: endpoint.base_url.clone(),
        served_model: offering.identifier.as_option().unwrap().value.clone(),
        provider_revision: offering.provider_revision.clone(),
        catalog_model_id: version.model_id.clone(),
        catalog_version: version.version.clone(),
        catalog_definition_sha256: hex::encode(definition.value.as_slice()),
        provider_subject: configuration
            .provider_subject
            .as_option()
            .map_or(SubjectEvidence::Unavailable, |subject| SubjectEvidence::Fingerprint {
                value: subject.value.clone(),
            }),
        credential_pin: None,
        issued_at,
        expires_at: issued_at + 60,
    }
}

fn encode(record: &ReceiptRecord) -> (Vec<u8>, ProviderValidationId) {
    let bytes = serde_json::to_vec(record).unwrap();
    let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&bytes).as_bytes())).unwrap();
    (bytes, id)
}

fn revision(value: u64) -> StreamPosition {
    StreamPosition::try_new(value).unwrap()
}

fn verify_fixture(
    record: &ReceiptRecord,
    tenant: &TenantAccount,
    state: &ProviderConnectionState,
    revision: StreamPosition,
    now: u64,
) -> Result<VerifiedValidationReceipt, ProviderValidationReceiptError> {
    let (bytes, id) = encode(record);
    verify_record(
        &bytes,
        tenant,
        state,
        revision,
        &id,
        UNIX_EPOCH + Duration::from_secs(now),
    )
}

#[test]
fn only_v3_openai_receipts_carry_a_canonical_non_nil_command() {
    let (registration, _) = state_with_subject(None);
    let tenant = tenant();
    let mut record = record_for(&tenant, &registration, revision(5), 100);
    record.kind = ValidationKind::OpenaiResponsesBearerActivationV3;
    let command = uuid::Uuid::new_v4();
    let mut value = serde_json::to_value(&record).unwrap();
    let decode = |value: &serde_json::Value| {
        let bytes = serde_json::to_vec(value).unwrap();
        let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&bytes).as_bytes())).unwrap();
        receipt_record(&bytes, &tenant, &id)
    };
    assert!(matches!(decode(&value), Err(Error::Malformed)));
    for invalid in [
        uuid::Uuid::nil().to_string(),
        command.simple().to_string(),
        "invalid".to_owned(),
    ] {
        value["command_id"] = invalid.into();
        assert!(matches!(decode(&value), Err(Error::Malformed)));
    }
    value["command_id"] = command.to_string().into();
    assert_eq!(decode(&value).unwrap().command_id, Some(CommandId::new(command)));
    for kind in [
        ValidationKind::OpenaiResponsesBearerActivationV1,
        ValidationKind::OpenaiResponsesBearerActivationV2,
    ] {
        value["kind"] = serde_json::to_value(kind).unwrap();
        assert!(matches!(decode(&value), Err(Error::Malformed)));
    }
}

#[test]
fn checks_receipt_purpose_window_and_exact_pending_route() {
    let (registration, state) = state_with_subject(Some("provider-subject-1"));
    let tenant = tenant();
    let position = revision(5);
    let mut record = record_for(&tenant, &registration, position, 100);
    let verified = verify_fixture(&record, &tenant, &state, position, 101).unwrap();
    assert_eq!(verified.expires_at(), UNIX_EPOCH + Duration::from_secs(160));
    assert_eq!(verified.into_validation().evidence().binding_id.as_str(), "binding-1");

    for time in [99, 160] {
        assert!(matches!(
            verify_fixture(&record, &tenant, &state, position, time),
            Err(Error::Expired)
        ));
    }
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, revision(6), 101),
        Err(Error::Mismatch)
    ));
    let revoked = state.clone().evolve(&revoked_event(&registration)).unwrap();
    assert!(matches!(
        verify_fixture(&record, &tenant, &revoked, position, 101),
        Err(Error::Mismatch)
    ));

    let (bytes, _) = encode(&record);
    let mut other_purpose: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    other_purpose["kind"] = serde_json::json!("discovery");
    let bytes = serde_json::to_vec(&other_purpose).unwrap();
    let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&bytes).as_bytes())).unwrap();
    assert!(matches!(
        verify_record(
            &bytes,
            &tenant,
            &state,
            position,
            &id,
            UNIX_EPOCH + Duration::from_secs(101)
        ),
        Err(Error::Malformed)
    ));

    record.catalog_definition_sha256 = hex::encode(Sha256Digest::of(b"another model definition").as_bytes());
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.served_model = "another-model".to_owned();
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.base_url = "https://example.com/v1".to_owned();
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.binding_configuration_sha256 = hex::encode(Sha256Digest::of(b"another binding").as_bytes());
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.provider_subject = SubjectEvidence::Unavailable;
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
}

fn stream_config() -> Config {
    Config {
        name: PROVIDER_VALIDATION_STREAM.to_owned(),
        subjects: vec![PROVIDER_VALIDATION_SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

#[test]
fn refuses_mutable_or_overbroad_receipt_streams() {
    let config = stream_config();
    validate_stream(&config).unwrap();
    assert!(matches!(
        validate_stream(&Config {
            deny_purge: false,
            ..config.clone()
        }),
        Err(ProviderValidationReceiptError::Protection(_))
    ));
    assert!(matches!(
        validate_stream(&Config {
            subjects: vec![format!("{SUBJECT_PREFIX}.>")],
            ..config
        }),
        Err(ProviderValidationReceiptError::Topology)
    ));
}

pub(in crate::provider_connection) async fn publish_fixture(
    js: &Context,
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
) -> ProviderValidationId {
    js.create_stream(stream_config()).await.unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (bytes, id) = encode(&record_for(tenant, registration, revision, now));
    js.publish(receipt_subject(tenant, &id).unwrap(), bytes.into())
        .await
        .unwrap()
        .await
        .unwrap();
    id
}

pub(in crate::provider_connection) async fn publish_fixture_with_pin(
    js: &Context,
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
    version: CredentialVersion,
    digest: &Sha256Digest,
) -> ProviderValidationId {
    js.create_stream(stream_config()).await.unwrap();
    let receipts = ProviderValidationReceipts::open(js).await.unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut record = record_for(tenant, registration, revision, now);
    record.kind = ValidationKind::OpenaiResponsesBearerActivationV2;
    record.credential_pin = Some(CredentialPinRecord {
        version: version.get(),
        credential_sha256: hex::encode(digest.as_bytes()),
    });
    issuer::publish_receipt(&receipts, tenant, &record).await.unwrap()
}

#[tokio::test]
async fn reads_exact_immutable_receipt_under_authenticated_tenant() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let owner = tenant();
    let other = tenant();
    let (registration, state) = state_with_subject(None);
    let position = revision(19);
    let id = publish_fixture(&js, &owner, &registration, position).await;
    let receipts = ProviderValidationReceipts::open(&js).await.unwrap();
    let subject = receipt_subject(&owner, &id).unwrap();

    let verified = receipts
        .verify(&owner, &state, position, &id)
        .await
        .unwrap()
        .into_validation();
    assert_eq!(verified.validation_id(), &id);
    assert_eq!(verified.evidence().provider_subject, None);
    let command = ActivateProviderConnection::from_trusted_validation(
        ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap(),
        verified,
    );
    let (active, _) = evaluate_decision(state.clone(), &command).unwrap();
    assert!(
        receipts
            .active_credential_pin(&owner, &active, &id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        receipts.verify(&other, &state, position, &id).await,
        Err(Error::NotFound)
    ));

    js.publish(subject, "{}".into()).await.unwrap().await.unwrap();
    assert!(matches!(
        receipts.verify(&owner, &state, position, &id).await,
        Err(Error::Integrity)
    ));
}

#[tokio::test]
async fn publishes_a_first_write_only_receipt_and_pins_the_active_credential() {
    check_active_pin(None).await;
}

#[tokio::test]
async fn signed_in_receipt_pins_the_session_credential_after_activation() {
    check_active_pin(Some(CommandId::new(uuid::Uuid::new_v4()))).await;
}

async fn check_active_pin(command_id: Option<CommandId>) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(stream_config()).await.unwrap();
    let receipts = ProviderValidationReceipts::open(&js).await.unwrap();

    let tenant = tenant();
    let (registration, pending) = state_with_subject(None);
    let position = revision(19);
    let issued_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut record = record_for(&tenant, &registration, position, issued_at);
    let fingerprint = Sha256Digest::of(b"custody-assigned credential digest");
    record.command_id = command_id;
    record.kind = match command_id {
        None => ValidationKind::OpenaiResponsesBearerActivationV2,
        Some(_) => ValidationKind::OpenaiResponsesBearerActivationV3,
    };
    record.credential_pin = Some(CredentialPinRecord {
        version: 7,
        credential_sha256: hex::encode(fingerprint.as_bytes()),
    });
    let id = issuer::publish_receipt(&receipts, &tenant, &record).await.unwrap();
    assert!(issuer::publish_receipt(&receipts, &tenant, &record).await.is_err());

    let verified = receipts.verify(&tenant, &pending, position, &id).await.unwrap();
    assert_eq!(verified.command_id(), command_id);
    let pin = verified.credential_pin().unwrap();
    assert_eq!(pin.version().get(), 7);
    assert_eq!(pin.credential_digest(), &fingerprint);
    let connection = ProviderConnectionId::parse(record.connection_id.clone()).unwrap();
    let command = ActivateProviderConnection::from_trusted_validation(connection, verified.into_validation());
    let (active, _) = evaluate_decision(pending.clone(), &command).unwrap();
    assert!(matches!(
        receipts.active_credential_pin(&tenant, &pending, &id).await,
        Err(Error::Mismatch)
    ));
    let pin = receipts
        .active_credential_pin(&tenant, &active, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pin.version().get(), 7);
    assert_eq!(pin.credential_digest(), &fingerprint);
    let revoked = active.clone().evolve(&revoked_event(&registration)).unwrap();
    assert!(matches!(
        receipts.active_credential_pin(&tenant, &revoked, &id).await,
        Err(Error::Mismatch)
    ));

    record.issued_at = 10;
    record.expires_at = 11;
    let (bytes, expired_id) = encode(&record);
    assert!(matches!(
        verify_record(&bytes, &tenant, &pending, position, &expired_id, SystemTime::now()),
        Err(Error::Expired)
    ));
    let expired_pin = verify_active_record(&bytes, &tenant, &active, &expired_id)
        .unwrap()
        .unwrap();
    assert_eq!(expired_pin, pin);
}

#[test]
fn converse_receipts_require_a_version_pin_and_cannot_activate_responses() {
    let tenant = tenant();
    let (registration, pending) = state_with_subject(None);
    let position = revision(19);
    let mut record = record_for(&tenant, &registration, position, 1000);
    record.kind = ValidationKind::BedrockConverseBearerActivationV1;
    assert!(matches!(record.validated_pin(), Err(Error::Malformed)));
    record.credential_pin = Some(CredentialPinRecord {
        version: 1,
        credential_sha256: hex::encode(Sha256Digest::of(b"custody pin").as_bytes()),
    });
    assert!(matches!(
        verify_fixture(&record, &tenant, &pending, position, 1001),
        Err(Error::Mismatch)
    ));
    record.kind = ValidationKind::BedrockConverseBearerActivationV2;
    assert!(matches!(
        verify_fixture(&record, &tenant, &pending, position, 1001),
        Err(Error::Malformed)
    ));
}
