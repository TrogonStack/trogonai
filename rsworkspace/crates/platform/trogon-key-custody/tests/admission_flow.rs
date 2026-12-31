#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogon_decider_runtime::{CommandError, InMemoryStore, StoreError, StreamAppendError, StreamPosition};
use trogon_key_custody::{
    AdmissionView, BindExternalKeyCommand, InMemoryProjection, KeyCustodyProjection, KeyCustodyRepository, ObservedAt,
    PauseKeyBackendCommand, ProjectedKeyState, ProjectedKeyStateObservation, RegisterKeyBackendCommand,
    RepositoryRegistrationReader, RetireKeyBackendCommand, ValidateKeyBackendCommand, apply_events,
};
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, KeyOperationError, KeyPurpose, KeyRef, KeyUsage, KeyUseDenialReason,
    ResourceId, ResourceTypeId, TenantId, authorize_key_use,
};

use trogon_key_custody::test_support::{
    binding_validation, connected_validation, openbao_locator, tenant_configuration,
};

struct Fixture {
    repository: KeyCustodyRepository<InMemoryStore>,
    projection: InMemoryProjection,
    position: StreamPosition,
}

async fn registered() -> Fixture {
    let repository = KeyCustodyRepository::new(InMemoryStore::new());
    let projection = InMemoryProjection::new();
    let command =
        RegisterKeyBackendCommand::new("backend-1", tenant_configuration("tenant-a")).expect("valid registration");
    let result = repository.register(&command).await.expect("register");
    apply_events(&projection, result.events()).await.expect("project");
    Fixture {
        repository,
        projection,
        position: result.stream_position(),
    }
}

async fn active() -> Fixture {
    let mut fixture = registered().await;
    let command = ValidateKeyBackendCommand::new("backend-1", connected_validation(1)).expect("valid validation");
    let result = fixture
        .repository
        .execute(&command, fixture.position)
        .await
        .expect("validate");
    apply_events(&fixture.projection, result.events())
        .await
        .expect("project");
    fixture.position = result.stream_position();
    fixture
}

async fn bound() -> Fixture {
    let mut fixture = active().await;
    let command = BindExternalKeyCommand::new(
        "backend-1",
        "key-ref-1",
        "purpose-1",
        openbao_locator(),
        vec![trogonai_key_custody_proto::key_custody::v1alpha1::KeyCapability::EnvelopeWrapping],
        binding_validation(),
    )
    .expect("valid bind");
    let result = fixture
        .repository
        .execute(&command, fixture.position)
        .await
        .expect("bind");
    apply_events(&fixture.projection, result.events())
        .await
        .expect("project");
    fixture.position = result.stream_position();
    fixture
}

fn view(fixture: &Fixture) -> AdmissionView<InMemoryProjection, RepositoryRegistrationReader<InMemoryStore>> {
    AdmissionView::new(
        fixture.projection.clone(),
        RepositoryRegistrationReader::new(fixture.repository.clone()),
    )
}

fn key_ref() -> KeyRef {
    KeyRef::new("key-ref-1").expect("key ref")
}

fn authenticated(tenant: &str, purpose: &str) -> AuthenticatedBinding {
    AuthenticatedBinding::new(
        TenantId::new(tenant).expect("tenant"),
        ResourceTypeId::new("resource-type").expect("resource type"),
        ResourceId::new("resource-1").expect("resource"),
        KeyPurpose::new(purpose).expect("purpose"),
        BindingVersion::new(1).expect("binding version"),
    )
}

#[tokio::test]
async fn a_bound_active_key_admits_wrap_and_unwrap() {
    let fixture = bound().await;
    let view = view(&fixture);
    authorize_key_use(
        &view,
        &key_ref(),
        &authenticated("tenant-a", "purpose-1"),
        KeyUsage::Wrap,
    )
    .await
    .expect("wrap admitted");
    authorize_key_use(
        &view,
        &key_ref(),
        &authenticated("tenant-a", "purpose-1"),
        KeyUsage::Unwrap,
    )
    .await
    .expect("unwrap admitted");
}

#[tokio::test]
async fn a_committed_pause_is_observed_even_when_the_projection_is_stale() {
    let mut fixture = bound().await;
    let pause = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    let result = fixture
        .repository
        .execute(&pause, fixture.position)
        .await
        .expect("pause commits");
    fixture.position = result.stream_position();

    // Deliberately do not apply the pause event to the projection. The
    // authoritative read must still refuse the key use.
    let view = view(&fixture);
    assert_eq!(
        view.authorize_backend("backend-1").await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
    );
    for usage in [KeyUsage::Wrap, KeyUsage::Unwrap] {
        assert_eq!(
            authorize_key_use(&view, &key_ref(), &authenticated("tenant-a", "purpose-1"), usage).await,
            Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused))
        );
    }
}

#[tokio::test]
async fn observed_key_state_gates_wrap_and_unwrap() {
    let fixture = bound().await;
    fixture
        .projection
        .observe_key_state(
            "key-ref-1",
            ProjectedKeyStateObservation::new(ProjectedKeyState::DecryptOnly, ObservedAt::new(1, 0).unwrap()),
        )
        .await
        .expect("observe");
    let view = view(&fixture);
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-a", "purpose-1"),
            KeyUsage::Wrap
        )
        .await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState))
    );
    authorize_key_use(
        &view,
        &key_ref(),
        &authenticated("tenant-a", "purpose-1"),
        KeyUsage::Unwrap,
    )
    .await
    .expect("decrypt-only still unwraps");

    fixture
        .projection
        .observe_key_state(
            "key-ref-1",
            ProjectedKeyStateObservation::new(ProjectedKeyState::Disabled, ObservedAt::new(1, 0).unwrap()),
        )
        .await
        .expect("observe");
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-a", "purpose-1"),
            KeyUsage::Unwrap
        )
        .await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState))
    );
}

#[tokio::test]
async fn tenant_and_purpose_mismatch_are_binding_mismatch() {
    let fixture = bound().await;
    let view = view(&fixture);
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-b", "purpose-1"),
            KeyUsage::Wrap
        )
        .await,
        Err(KeyOperationError::BindingMismatch)
    );
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-a", "purpose-2"),
            KeyUsage::Wrap
        )
        .await,
        Err(KeyOperationError::BindingMismatch)
    );
}

#[tokio::test]
async fn a_tampered_projected_key_ref_fails_closed() {
    let fixture = bound().await;
    fixture
        .projection
        .update_binding_for_test("key-ref-1", |binding| binding.key_ref = "key-ref-other".into());
    let view = view(&fixture);
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-a", "purpose-1"),
            KeyUsage::Wrap
        )
        .await,
        Err(KeyOperationError::BindingMismatch)
    );
}

#[tokio::test]
async fn a_tampered_projected_tenant_fails_closed() {
    let fixture = bound().await;
    fixture
        .projection
        .update_binding_for_test("key-ref-1", |binding| binding.tenant = "tenant-b".into());
    let view = view(&fixture);
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-a", "purpose-1"),
            KeyUsage::Wrap
        )
        .await,
        Err(KeyOperationError::BindingMismatch)
    );
}

#[tokio::test]
async fn a_missing_key_is_denied_without_a_resource_oracle() {
    let fixture = bound().await;
    let view = view(&fixture);
    let missing = KeyRef::new("key-ref-missing").expect("key ref");
    assert_eq!(
        authorize_key_use(&view, &missing, &authenticated("tenant-a", "purpose-1"), KeyUsage::Wrap).await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))
    );
}

#[tokio::test]
async fn retired_registration_blocks_use() {
    let fixture = bound().await;
    let retire = RetireKeyBackendCommand::new("backend-1").expect("valid retire");
    let result = fixture
        .repository
        .execute(&retire, fixture.position)
        .await
        .expect("retire");
    apply_events(&fixture.projection, result.events())
        .await
        .expect("project");
    let view = view(&fixture);
    assert_eq!(
        authorize_key_use(
            &view,
            &key_ref(),
            &authenticated("tenant-a", "purpose-1"),
            KeyUsage::Wrap
        )
        .await,
        Err(KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive))
    );
}

#[tokio::test]
async fn a_stale_expected_revision_is_rejected() {
    let fixture = bound().await;
    let pause = PauseKeyBackendCommand::new("backend-1").expect("valid pause");
    let error = fixture
        .repository
        .execute(&pause, StreamPosition::try_new(1).expect("position"))
        .await
        .expect_err("stale revision must conflict");
    assert!(matches!(
        error,
        CommandError::Store(StoreError::Append(StreamAppendError::WriteConflict { .. }))
    ));
}
