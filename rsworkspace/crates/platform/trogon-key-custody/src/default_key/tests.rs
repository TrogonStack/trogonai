use std::str::FromStr;

use async_nats::jetstream::kv;
use buffa::MessageField;
use trogon_decider::evaluate_decision;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket};
use trogon_decider_runtime::{CommandError, CommandId, InMemoryStore, StoreError, StreamAppendError, StreamPosition};
use trogon_key_management::{
    KeyAdmissionView, KeyBinding, KeyOperationError, KeyPurpose, KeyRef, KeyState, KeyUsage, KeyUseDenialReason,
    TenantId,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use super::*;
use crate::commands::{
    BindExternalKeyCommand, PauseKeyBackendCommand, RegisterKeyBackendCommand, ValidateKeyBackendCommand,
};
use crate::projection::{
    AdmissionView, InMemoryProjection, KeyCustodyProjection, ObservedAt, ProjectedKeyState,
    ProjectedKeyStateObservation,
};
use crate::registration_dispatch::AuthenticatedTenant;
use crate::repository::{KeyCustodyRepository, RepositoryRegistrationReader, apply_events};
use crate::routing::DefaultKeyRouter;
use crate::test_support::{
    binding_validation, connected_validation, openbao_locator, platform_configuration, tenant_configuration,
};

fn decide(state: DefaultKeyState, command: &SetDefaultKeyCommand) -> Result<DefaultKeyState, SetDefaultKeyDecideError> {
    evaluate_decision(state, command)
        .map(|(state, _events)| state)
        .map_err(|error| match error {
            trogon_decider::DecisionError::Rejected(error) => error,
            trogon_decider::DecisionError::Evolve(error) => {
                panic!("unexpected evolve failure: {error}")
            }
        })
}

fn command_id(value: u128) -> CommandId {
    CommandId::from_str(&format!("00000000-0000-0000-0000-{value:012x}")).expect("command id")
}

fn tenant(value: &str) -> TenantId {
    TenantId::new(value).expect("tenant")
}

fn purpose(value: &str) -> KeyPurpose {
    KeyPurpose::new(value).expect("purpose")
}

fn key_ref(value: &str) -> KeyRef {
    KeyRef::new(value).expect("key ref")
}

fn set_command(tenant_id: &str, purpose_value: &str, key_ref_value: &str) -> SetDefaultKeyCommand {
    SetDefaultKeyCommand::new(tenant_id, purpose_value, key_ref_value).expect("valid command")
}

#[test]
fn stream_identity_is_exact_tenant_and_purpose() {
    assert_eq!(
        default_key_stream_id("tenant-a", "purpose-1"),
        default_key_stream_id("tenant-a", "purpose-1")
    );
    assert_ne!(
        default_key_stream_id("tenant-a", "purpose-1"),
        default_key_stream_id("tenant-a", "purpose-2")
    );
    assert_ne!(
        default_key_stream_id("tenant-a", "purpose-1"),
        default_key_stream_id("tenant-b", "purpose-1")
    );
    // A separator in either value cannot alias another tenant/purpose pair.
    assert_ne!(
        default_key_stream_id("tenant-a", "purpose-1"),
        default_key_stream_id("tenant-a-purpose", "1")
    );
}

#[test]
fn decider_emits_the_default_and_replay_resolves_the_latest() {
    let first = set_command("tenant-a", "purpose-1", "key-ref-1");
    let state = decide(DefaultKeyState::default(), &first).expect("first default");
    assert_eq!(
        state.current(),
        Some(&DefaultKey {
            tenant: "tenant-a".to_string(),
            purpose: "purpose-1".to_string(),
            key_ref: "key-ref-1".to_string(),
        })
    );

    let second = set_command("tenant-a", "purpose-1", "key-ref-2");
    let state = decide(state, &second).expect("replacement default");
    let resolved = state.resolve_for_new_envelope().expect("latest default");
    assert_eq!(resolved.key_ref, "key-ref-2");
}

#[test]
fn decider_rejects_a_different_stream_identity() {
    let state = decide(
        DefaultKeyState::default(),
        &set_command("tenant-a", "purpose-1", "key-ref-1"),
    )
    .expect("first default");
    let other = set_command("tenant-a", "purpose-2", "key-ref-2");
    assert_eq!(
        decide(state, &other),
        Err(SetDefaultKeyDecideError::StreamIdentityMismatch)
    );
}

#[test]
fn command_from_proto_requires_tenant_purpose_and_key_ref() {
    let mut command = pb::SetDefaultKey::default();
    assert_eq!(
        set_default_key_from_proto(&command),
        Err(SetDefaultKeyDecideError::Invalid("tenant"))
    );

    command.tenant = MessageField::some(NodeId {
        value: "tenant-a".to_string(),
    });
    assert_eq!(
        set_default_key_from_proto(&command),
        Err(SetDefaultKeyDecideError::Invalid("purpose"))
    );

    command.purpose = MessageField::some(pb::KeyPurpose {
        value: "purpose-1".to_string(),
    });
    assert_eq!(
        set_default_key_from_proto(&command),
        Err(SetDefaultKeyDecideError::Invalid("key_ref"))
    );

    command.key_ref = MessageField::some(pb::KeyRef {
        value: "key-ref-1".to_string(),
    });
    let decoded = set_default_key_from_proto(&command).expect("complete command");
    assert_eq!(decoded.tenant(), "tenant-a");
    assert_eq!(decoded.purpose(), "purpose-1");
    assert_eq!(decoded.key_ref(), "key-ref-1");
}

#[test]
fn event_codec_round_trips_and_rejects_foreign_types() {
    let event = DefaultKeyEvent::from_event(pb::default_key_event::Event::DefaultKeySet(Box::new(
        pb::DefaultKeySet {
            tenant: MessageField::some(NodeId {
                value: "tenant-a".to_string(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: "purpose-1".to_string(),
            }),
            key_ref: MessageField::some(pb::KeyRef {
                value: "key-ref-1".to_string(),
            }),
        },
    )));
    assert_eq!(
        EventType::event_type(&event).expect("event type"),
        DEFAULT_KEY_EVENT_TYPE
    );

    let encoded = EventEncode::encode(&event).expect("encodes");
    let decoded = <DefaultKeyEvent as trogon_decider::EventDecode>::decode(trogon_decider::EventData::new(
        DEFAULT_KEY_EVENT_TYPE,
        &encoded,
    ))
    .expect("decodes");
    assert_eq!(decoded, Some(event));

    let error = <DefaultKeyEvent as trogon_decider::EventDecode>::decode(trogon_decider::EventData::new(
        "foreign.event.v1",
        b"{}",
    ));
    assert!(matches!(error, Err(EventPayloadError::UnknownEventType { .. })));

    let empty = pb::DefaultKeyEvent::default().encode_to_vec();
    assert!(matches!(
        <DefaultKeyEvent as trogon_decider::EventDecode>::decode(trogon_decider::EventData::new(
            DEFAULT_KEY_EVENT_TYPE,
            &empty,
        )),
        Err(EventPayloadError::MissingEvent)
    ));
}

#[tokio::test]
async fn repository_creates_then_updates_at_the_expected_revision() {
    let repository = DefaultKeyRepository::new(InMemoryStore::new());
    let first_command = set_command("tenant-a", "purpose-1", "key-ref-1");
    let first = repository.set_default_key(&first_command).await.expect("first default");

    let loaded = repository.load("tenant-a", "purpose-1").await.expect("load");
    assert_eq!(loaded.position, Some(first.stream_position()));
    assert_eq!(loaded.state.current().expect("current").key_ref, "key-ref-1");

    let second_command = set_command("tenant-a", "purpose-1", "key-ref-2");
    let second = repository
        .execute(&second_command, first.stream_position())
        .await
        .expect("second default");
    assert_eq!(
        repository
            .latest_default("tenant-a", "purpose-1")
            .await
            .expect("latest")
            .expect("default")
            .key_ref,
        "key-ref-2"
    );

    let stale = repository
        .execute(&first_command, first.stream_position())
        .await
        .expect_err("stale revision must conflict");
    assert!(matches!(
        stale,
        CommandError::Store(StoreError::Append(StreamAppendError::WriteConflict { .. }))
    ));
    assert_ne!(first.stream_position(), second.stream_position());
}

#[tokio::test]
async fn an_initial_default_command_cannot_replace_the_committed_default() {
    let repository = DefaultKeyRepository::new(InMemoryStore::new());
    repository
        .set_default_key(&set_command("tenant-a", "purpose-1", "key-ref-1"))
        .await
        .expect("first default");
    assert!(
        repository
            .set_default_key(&set_command("tenant-a", "purpose-1", "key-ref-2"))
            .await
            .is_err()
    );
    assert_eq!(
        repository
            .latest_default("tenant-a", "purpose-1")
            .await
            .expect("latest")
            .expect("default")
            .key_ref,
        "key-ref-1"
    );
}

#[tokio::test]
async fn default_streams_are_isolated_by_tenant_and_purpose() {
    let repository = DefaultKeyRepository::new(InMemoryStore::new());
    repository
        .set_default_key(&set_command("tenant-a", "purpose-1", "key-ref-1"))
        .await
        .expect("tenant a purpose 1");
    repository
        .set_default_key(&set_command("tenant-a", "purpose-2", "key-ref-2"))
        .await
        .expect("tenant a purpose 2");
    repository
        .set_default_key(&set_command("tenant-b", "purpose-1", "key-ref-3"))
        .await
        .expect("tenant b purpose 1");

    assert_eq!(
        repository
            .latest_default("tenant-a", "purpose-1")
            .await
            .expect("load")
            .expect("default")
            .key_ref,
        "key-ref-1"
    );
    assert_eq!(
        repository
            .latest_default("tenant-a", "purpose-2")
            .await
            .expect("load")
            .expect("default")
            .key_ref,
        "key-ref-2"
    );
    assert_eq!(
        repository
            .latest_default("tenant-b", "purpose-1")
            .await
            .expect("load")
            .expect("default")
            .key_ref,
        "key-ref-3"
    );
    assert!(
        repository
            .latest_default("tenant-b", "purpose-2")
            .await
            .expect("load")
            .is_none()
    );
}

struct Fixture {
    custody: KeyCustodyRepository<InMemoryStore>,
    projection: InMemoryProjection,
    position: StreamPosition,
}

async fn registered_fixture() -> Fixture {
    let custody = KeyCustodyRepository::new(InMemoryStore::new());
    let projection = InMemoryProjection::new();
    let register = RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("register");
    let registered = custody.register(&register).await.expect("registered");
    apply_events(&projection, registered.events())
        .await
        .expect("project registration");
    Fixture {
        custody,
        projection,
        position: registered.stream_position(),
    }
}

async fn active_fixture() -> Fixture {
    let mut fixture = registered_fixture().await;
    let validate = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("validate");
    let validated = fixture
        .custody
        .execute(&validate, fixture.position)
        .await
        .expect("validated");
    apply_events(&fixture.projection, validated.events())
        .await
        .expect("project validation");
    fixture.position = validated.stream_position();
    fixture
}

async fn bind_key(fixture: &mut Fixture, key_ref_value: &str) {
    let bind = BindExternalKeyCommand::new(
        "backend-1",
        key_ref_value,
        "purpose-1",
        openbao_locator(),
        vec![pb::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("bind");
    let bound = fixture.custody.execute(&bind, fixture.position).await.expect("bound");
    apply_events(&fixture.projection, bound.events())
        .await
        .expect("project binding");
    fixture.position = bound.stream_position();
}

async fn bound_fixture() -> Fixture {
    let mut fixture = active_fixture().await;
    bind_key(&mut fixture, "key-ref-1").await;
    fixture
}

type TestDispatch =
    DefaultKeyDispatch<InMemoryStore, AdmissionView<InMemoryProjection, RepositoryRegistrationReader<InMemoryStore>>>;

fn dispatch(fixture: &Fixture) -> TestDispatch {
    DefaultKeyDispatch::new(
        DefaultKeyRepository::new(InMemoryStore::new()),
        AdmissionView::new(
            fixture.projection.clone(),
            RepositoryRegistrationReader::new(fixture.custody.clone()),
        ),
    )
}

fn request(
    command: u128,
    tenant_id: &str,
    purpose_value: &str,
    key_ref_value: &str,
    expected_revision: Option<StreamPosition>,
) -> SetDefaultKeyRequest {
    SetDefaultKeyRequest::new(
        command_id(command),
        tenant(tenant_id),
        purpose(purpose_value),
        key_ref(key_ref_value),
        expected_revision,
    )
}

#[tokio::test]
async fn dispatch_admits_the_tenant_admin_and_resolves_the_latest_default() {
    let fixture = bound_fixture().await;
    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));

    let committed = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect("set default");
    assert!(!committed.already_committed);
    assert_eq!(committed.key_ref, key_ref("key-ref-1"));

    let latest = dispatch
        .repository()
        .latest_default("tenant-a", "purpose-1")
        .await
        .expect("load")
        .expect("default");
    assert_eq!(latest.key_ref, "key-ref-1");

    let retry = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect("idempotent retry");
    assert!(retry.already_committed);
    assert_eq!(retry.stream_position, committed.stream_position);

    let new_request = dispatch
        .set_default_key(&caller, request(2, "tenant-a", "purpose-1", "key-ref-1", None))
        .await;
    assert!(matches!(new_request, Err(SetDefaultKeyError::ExpectedRevisionRequired)));
}

#[tokio::test]
async fn dispatch_rejects_a_caller_from_another_tenant() {
    let fixture = bound_fixture().await;
    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-b"));

    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect_err("not the tenant admin");
    assert!(matches!(error, SetDefaultKeyError::NotTenantAdmin(tenant) if tenant == "tenant-a"));
}

#[tokio::test]
async fn dispatch_rejects_an_unbound_key_ref() {
    let fixture = bound_fixture().await;
    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));

    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-missing", None))
        .await
        .expect_err("unbound key ref");
    assert!(matches!(error, SetDefaultKeyError::KeyRefNotFound));
}

#[tokio::test]
async fn dispatch_rejects_a_key_bound_to_another_purpose() {
    let fixture = bound_fixture().await;
    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));

    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-2", "key-ref-1", None))
        .await
        .expect_err("purpose mismatch");
    assert!(matches!(error, SetDefaultKeyError::BindingMismatch));
}

#[tokio::test]
async fn dispatch_rejects_a_paused_backend() {
    let mut fixture = bound_fixture().await;
    let pause = PauseKeyBackendCommand::new("backend-1").expect("pause");
    let paused = fixture
        .custody
        .execute(&pause, fixture.position)
        .await
        .expect("pause commits");
    apply_events(&fixture.projection, paused.events())
        .await
        .expect("project pause");
    fixture.position = paused.stream_position();

    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));
    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect_err("paused backend");
    assert!(matches!(error, SetDefaultKeyError::BackendPaused));
}

#[tokio::test]
async fn dispatch_rejects_a_key_state_that_cannot_wrap() {
    let fixture = bound_fixture().await;
    fixture
        .projection
        .observe_key_state(
            "key-ref-1",
            ProjectedKeyStateObservation::new(ProjectedKeyState::Disabled, ObservedAt::new(1, 0).unwrap()),
        )
        .await
        .expect("observe disabled");
    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));

    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect_err("disabled key");
    assert!(matches!(error, SetDefaultKeyError::NotWrapEligible));
}

#[tokio::test]
async fn dispatch_requires_and_checks_the_expected_revision() {
    let mut fixture = bound_fixture().await;
    bind_key(&mut fixture, "key-ref-2").await;
    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));

    let first = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect("first default");

    let missing_revision = dispatch
        .set_default_key(&caller, request(2, "tenant-a", "purpose-1", "key-ref-2", None))
        .await
        .expect_err("existing stream requires a revision");
    assert!(matches!(missing_revision, SetDefaultKeyError::ExpectedRevisionRequired));

    let second = dispatch
        .set_default_key(
            &caller,
            request(2, "tenant-a", "purpose-1", "key-ref-2", Some(first.stream_position)),
        )
        .await
        .expect("second default");

    let stale = dispatch
        .set_default_key(
            &caller,
            request(3, "tenant-a", "purpose-1", "key-ref-1", Some(first.stream_position)),
        )
        .await
        .expect_err("stale revision");
    assert!(matches!(
        stale,
        SetDefaultKeyError::RevisionMismatch { expected, actual: Some(actual) }
            if expected == first.stream_position && actual == second.stream_position
    ));

    let original = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect("recover the first command even after another default is selected");
    assert!(original.already_committed);
    assert_eq!(original.stream_position, first.stream_position);
    let conflict = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-2", None))
        .await;
    assert!(matches!(conflict, Err(SetDefaultKeyError::IdempotencyConflict)));
}

#[derive(Clone)]
struct FixedAdmission(Result<KeyBinding, KeyOperationError>);

impl KeyAdmissionView for FixedAdmission {
    async fn binding(&self, _key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        self.0.clone()
    }
}

#[tokio::test]
async fn dispatch_maps_typed_admission_rejections() {
    let repository = DefaultKeyRepository::new(InMemoryStore::new());
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));
    let base = KeyBinding::new(
        key_ref("key-ref-1"),
        tenant("tenant-a"),
        purpose("purpose-1"),
        KeyState::Active,
        trogon_key_management::KeyAdmission::Enabled,
        trogon_key_management::KeyBackendLifecycle::Active,
        vec![trogon_key_management::KeyCapability::EnvelopeWrapping],
    );

    let cases = [
        (
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive),
            "backend-not-active",
        ),
        (
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused),
            "backend-paused",
        ),
        (
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState),
            "key-state",
        ),
        (KeyOperationError::UnsupportedCapability, "capability"),
        (KeyOperationError::BindingMismatch, "binding"),
        (
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied),
            "missing",
        ),
    ];

    for (admission_error, label) in cases {
        let dispatch = DefaultKeyDispatch::new(repository.clone(), FixedAdmission(Err(admission_error)));
        let error = dispatch
            .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
            .await
            .expect_err(label);
        let expected = match label {
            "backend-not-active" => matches!(error, SetDefaultKeyError::BackendNotActive),
            "backend-paused" => matches!(error, SetDefaultKeyError::BackendPaused),
            "key-state" => matches!(error, SetDefaultKeyError::NotWrapEligible),
            "capability" => matches!(error, SetDefaultKeyError::UnsupportedCapability),
            "binding" => matches!(error, SetDefaultKeyError::BindingMismatch),
            "missing" => matches!(error, SetDefaultKeyError::KeyRefNotFound),
            _ => false,
        };
        assert!(expected, "unexpected mapping for {label}: {error:?}");
    }

    let wrong_key = KeyBinding::new(
        key_ref("key-ref-other"),
        tenant("tenant-a"),
        purpose("purpose-1"),
        KeyState::Active,
        trogon_key_management::KeyAdmission::Enabled,
        trogon_key_management::KeyBackendLifecycle::Active,
        vec![trogon_key_management::KeyCapability::EnvelopeWrapping],
    );
    let dispatch = DefaultKeyDispatch::new(repository, FixedAdmission(Ok(wrong_key)));
    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect_err("mismatched key ref");
    assert!(matches!(error, SetDefaultKeyError::KeyRefMismatch));

    let _ = base;
}

#[tokio::test]
async fn jetstream_default_key_stream_is_protected_and_revisioned() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events_stream = ensure_default_key_stream(&js).await.expect("protected stream");
    let config = &events_stream.cached_info().config;
    assert!(config.deny_delete);
    assert!(config.deny_purge);

    let snapshot_bucket = ensure_bucket(
        &js,
        kv::Config {
            bucket: "default_key_snapshots".to_string(),
            history: 1,
            ..Default::default()
        },
    )
    .await
    .expect("snapshot bucket");
    let store = JetStreamStore::builder(js, events_stream, snapshot_bucket).with_subject_resolver(
        DefaultKeySubjectResolver::new(KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX).expect("resolver"),
    );
    let repository = DefaultKeyRepository::new(store);

    let first = repository
        .set_default_key(&set_command("tenant-a", "purpose-1", "key-ref-1"))
        .await
        .expect("first default");
    let second = repository
        .execute(
            &set_command("tenant-a", "purpose-1", "key-ref-2"),
            first.stream_position(),
        )
        .await
        .expect("second default");
    assert_ne!(first.stream_position(), second.stream_position());

    assert_eq!(
        repository
            .latest_default("tenant-a", "purpose-1")
            .await
            .expect("latest")
            .expect("default")
            .key_ref,
        "key-ref-2"
    );
    assert!(
        repository
            .latest_default("tenant-a", "purpose-2")
            .await
            .expect("isolated")
            .is_none()
    );

    let stale = repository
        .execute(
            &set_command("tenant-a", "purpose-1", "key-ref-3"),
            first.stream_position(),
        )
        .await
        .expect_err("stale revision");
    assert!(matches!(
        stale,
        CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(
            _
        )))
    ));
}

#[test]
fn a_new_default_does_not_retarget_an_existing_envelope() {
    let state = decide(
        DefaultKeyState::default(),
        &set_command("tenant-a", "purpose-1", "key-ref-1"),
    )
    .expect("first default");

    // The write path persists the resolved reference with the envelope.
    let envelope_key_ref = state
        .resolve_for_new_envelope()
        .expect("default for new envelope")
        .key_ref
        .clone();
    assert_eq!(envelope_key_ref, "key-ref-1");

    let state = decide(state, &set_command("tenant-a", "purpose-1", "key-ref-2")).expect("replacement default");
    assert_eq!(
        state.resolve_for_new_envelope().expect("latest default").key_ref,
        "key-ref-2"
    );

    // The existing envelope keeps its stored reference; the new default is
    // policy for future envelopes only.
    assert_eq!(envelope_key_ref, "key-ref-1");
}

#[tokio::test]
async fn tenant_admin_resolution_uses_the_authoritative_registration_owner() {
    let fixture = active_fixture().await;
    let reader = RepositoryRegistrationReader::new(fixture.custody.clone());
    let caller = AuthenticatedTenant::new(tenant("tenant-a"));

    let admin = resolve_tenant_admin(&reader, &caller, "backend-1")
        .await
        .expect("tenant admin");
    assert_eq!(admin.tenant_id(), &tenant("tenant-a"));

    let other = AuthenticatedTenant::new(tenant("tenant-b"));
    let error = resolve_tenant_admin(&reader, &other, "backend-1")
        .await
        .expect_err("not the tenant admin");
    assert!(matches!(error, TenantAdminResolutionError::NotTenantAdmin(tenant) if tenant == "tenant-b"));

    let missing = resolve_tenant_admin(&reader, &caller, "missing")
        .await
        .expect_err("missing registration");
    assert!(matches!(missing, TenantAdminResolutionError::NotCommitted));
}

#[tokio::test]
async fn tenant_admin_resolution_refuses_a_platform_owned_registration() {
    let custody = KeyCustodyRepository::new(InMemoryStore::new());
    let register = RegisterKeyBackendCommand::new("backend-platform", platform_configuration()).expect("register");
    custody.register(&register).await.expect("registered");
    let reader = RepositoryRegistrationReader::new(custody);
    let caller = AuthenticatedTenant::new(tenant("tenant-a"));

    let error = resolve_tenant_admin(&reader, &caller, "backend-platform")
        .await
        .expect_err("platform owned");

    assert!(matches!(error, TenantAdminResolutionError::PlatformOwned));
}

#[tokio::test]
async fn dispatch_rejects_a_paused_backend_even_when_the_projection_is_stale() {
    let mut fixture = bound_fixture().await;
    let pause = PauseKeyBackendCommand::new("backend-1").expect("pause");
    let paused = fixture
        .custody
        .execute(&pause, fixture.position)
        .await
        .expect("pause commits");
    fixture.position = paused.stream_position();
    // Deliberately leave the projection at the pre-pause admission.

    let dispatch = dispatch(&fixture);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));
    let error = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect_err("paused backend");

    assert!(matches!(error, SetDefaultKeyError::BackendPaused));
}

#[tokio::test]
async fn a_new_default_does_not_retarget_an_existing_envelopes_stored_key_ref() {
    let mut fixture = bound_fixture().await;
    bind_key(&mut fixture, "key-ref-2").await;
    let defaults = DefaultKeyRepository::new(InMemoryStore::new());
    let admission = AdmissionView::new(
        fixture.projection.clone(),
        RepositoryRegistrationReader::new(fixture.custody.clone()),
    );
    let dispatch = DefaultKeyDispatch::new(defaults.clone(), admission.clone());
    let router = DefaultKeyRouter::new(defaults, admission);
    let caller = AuthenticatedTenantAdmin::new(tenant("tenant-a"));

    let first = dispatch
        .set_default_key(&caller, request(1, "tenant-a", "purpose-1", "key-ref-1", None))
        .await
        .expect("first default");
    let resolved = router
        .resolve_for_new_envelope(&tenant("tenant-a"), &purpose("purpose-1"))
        .await
        .expect("resolve first default");
    assert_eq!(resolved.key_ref, key_ref("key-ref-1"));

    let second = dispatch
        .set_default_key(
            &caller,
            request(2, "tenant-a", "purpose-1", "key-ref-2", Some(first.stream_position)),
        )
        .await
        .expect("replacement default");
    assert_ne!(second.stream_position, first.stream_position);
    let resolved = router
        .resolve_for_new_envelope(&tenant("tenant-a"), &purpose("purpose-1"))
        .await
        .expect("resolve replacement default");
    assert_eq!(resolved.key_ref, key_ref("key-ref-2"));

    // The envelope written under the first default keeps its stored KeyRef.
    let stored = router
        .resolve_existing(
            &key_ref("key-ref-1"),
            &tenant("tenant-a"),
            &purpose("purpose-1"),
            KeyUsage::Unwrap,
        )
        .await
        .expect("stored envelope key ref");
    assert_eq!(stored.key_ref, key_ref("key-ref-1"));
}
