use super::*;

struct FixedView(KeyBinding);

impl KeyAdmissionView for FixedView {
    async fn binding(&self, _: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        Ok(self.0.clone())
    }
}

struct FlipAfterExecute {
    client: reqwest::Client,
    view: TestView,
    paused: KeyBinding,
}

impl ExecuteHttp for FlipAfterExecute {
    type Error = reqwest::Error;

    async fn execute(&self, request: Request) -> Result<reqwest::Response, Self::Error> {
        let response = self.client.execute(request).await?;
        let _ = self.view.set(self.paused.clone());
        Ok(response)
    }
}

#[tokio::test]
async fn admission_state_and_capability_refuse_before_http() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let key = KeyRef::new("key")?;
    let binding = binding()?;
    for (state, admission, lifecycle, expected) in [
        (
            KeyState::Active,
            KeyAdmission::Paused,
            KeyBackendLifecycle::Active,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused),
        ),
        (
            KeyState::Active,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::PendingValidation,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive),
        ),
        (
            KeyState::Active,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Retired,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendNotActive),
        ),
        (
            KeyState::Disabled,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Active,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState),
        ),
        (
            KeyState::PendingDestruction,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Active,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState),
        ),
        (
            KeyState::Destroyed,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Active,
            KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState),
        ),
    ] {
        let view = TestView::default();
        view.set(key_binding(&key, &binding, state, admission, lifecycle))?;
        let backend = backend(&server.uri(), view)?;
        let error = backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding)
            .await
            .err()
            .ok_or("expected failure")?;
        assert_eq!(error.category(), expected);
    }
    let view = TestView::default();
    view.set(KeyBinding::new(
        key.clone(),
        binding.tenant().clone(),
        binding.purpose().clone(),
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        Vec::new(),
    ))?;
    let backend = backend(&server.uri(), view)?;
    assert_eq!(
        backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding)
            .await
            .err()
            .ok_or("expected failure")?
            .category(),
        KeyOperationError::UnsupportedCapability
    );
    assert!(server.received_requests().await.ok_or("missing requests")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn binding_tenant_and_purpose_must_match_exactly() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let key = KeyRef::new("key")?;
    for wrong in [
        AuthenticatedBinding::new(
            TenantId::new("other")?,
            ResourceTypeId::new("message")?,
            ResourceId::new("series:1")?,
            KeyPurpose::new("sealing")?,
            BindingVersion::new(1)?,
        ),
        AuthenticatedBinding::new(
            TenantId::new("tenant")?,
            ResourceTypeId::new("message")?,
            ResourceId::new("series:1")?,
            KeyPurpose::new("other")?,
            BindingVersion::new(1)?,
        ),
    ] {
        let view = TestView::default();
        view.set(key_binding(
            &key,
            &wrong,
            KeyState::Active,
            KeyAdmission::Enabled,
            KeyBackendLifecycle::Active,
        ))?;
        let backend = backend(&server.uri(), view)?;
        let error = backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding()?)
            .await
            .err()
            .ok_or("expected failure")?;
        assert_eq!(error.category(), KeyOperationError::BindingMismatch);
    }
    assert!(server.received_requests().await.ok_or("missing requests")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_view_returning_another_key_cannot_authorize_the_requested_key() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let key = KeyRef::new("key")?;
    let other = KeyRef::new("other")?;
    let view = FixedView(key_binding(
        &other,
        &binding()?,
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    ));
    let mut backend = OpenBaoTransit::with_http(
        no_redirect_client()?,
        Url::parse(&server.uri())?,
        Zeroizing::new("test-token".into()),
        Duration::from_millis(100),
        view,
    )?;
    backend.bind_key(key.clone(), "transit".into(), "sealing".into())?;
    assert_eq!(
        backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding()?)
            .await
            .err()
            .ok_or("expected failure")?
            .category(),
        KeyOperationError::BindingMismatch
    );
    Ok(())
}

#[tokio::test]
async fn an_unbound_key_is_refused_before_http() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let backend = OpenBaoTransit::with_http(
        no_redirect_client()?,
        Url::parse(&server.uri())?,
        Zeroizing::new("test-token".into()),
        Duration::from_millis(100),
        active_view()?,
    )?;
    assert_eq!(
        backend
            .wrap_dek(
                &KeyRef::new("key")?,
                Dek::new(Zeroizing::new(vec![0; 32]))?,
                &binding()?
            )
            .await
            .err()
            .ok_or("expected failure")?
            .category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)
    );
    assert!(server.received_requests().await.ok_or("missing requests")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn decrypt_only_admits_unwrap_but_not_wrap() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let key = KeyRef::new("key")?;
    let binding = binding()?;
    let view = TestView::default();
    view.set(key_binding(
        &key,
        &binding,
        KeyState::DecryptOnly,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    ))?;
    let backend = backend(&server.uri(), view)?;
    assert_eq!(
        backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding)
            .await
            .err()
            .ok_or("expected failure")?
            .category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::KeyState)
    );
    Mock::given(path("/v1/transit/decrypt/sealing"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": {"plaintext": STANDARD.encode([3; 32])}})),
        )
        .mount(&server)
        .await;
    let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, b"vault:v1:opaque".to_vec())?;
    assert_eq!(backend.unwrap_dek(&key, &wrapped, &binding).await?.expose(), &[3; 32]);
    Ok(())
}

#[tokio::test]
async fn live_admission_is_rechecked_after_the_provider_await() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let key = KeyRef::new("key")?;
    let binding = binding()?;
    let view = active_view()?;
    let paused = key_binding(
        &key,
        &binding,
        KeyState::Active,
        KeyAdmission::Paused,
        KeyBackendLifecycle::Active,
    );
    let transport = FlipAfterExecute {
        client: no_redirect_client()?,
        view: view.clone(),
        paused,
    };
    let mut backend = OpenBaoTransit::with_http(
        transport,
        Url::parse(&server.uri())?,
        Zeroizing::new("test-token".into()),
        Duration::from_millis(100),
        view,
    )?;
    backend.bind_key(key.clone(), "transit".into(), "sealing".into())?;
    Mock::given(path("/v1/transit/encrypt/sealing"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {"ciphertext": "vault:v1:opaque"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let error = backend
        .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding)
        .await
        .err()
        .ok_or("expected failure")?;
    assert_eq!(
        error.category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::BackendPaused)
    );
    Ok(())
}
