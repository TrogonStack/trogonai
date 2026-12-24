mod admission_tests;
mod openbao_tests;

use super::*;
use std::sync::{Arc, Mutex};
use trogon_key_management::{
    BindingVersion, KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyPurpose,
    KeyState, ResourceId, ResourceTypeId, TenantId,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, method, path},
};

pub(super) fn binding() -> Result<AuthenticatedBinding, Box<dyn std::error::Error>> {
    Ok(AuthenticatedBinding::new(
        TenantId::new("tenant")?,
        ResourceTypeId::new("message")?,
        ResourceId::new("series:1")?,
        KeyPurpose::new("sealing")?,
        BindingVersion::new(1)?,
    ))
}

pub(super) fn other_binding() -> Result<AuthenticatedBinding, Box<dyn std::error::Error>> {
    Ok(AuthenticatedBinding::new(
        TenantId::new("tenant")?,
        ResourceTypeId::new("message")?,
        ResourceId::new("series:2")?,
        KeyPurpose::new("sealing")?,
        BindingVersion::new(1)?,
    ))
}

pub(super) fn key_binding(
    key: &KeyRef,
    binding: &AuthenticatedBinding,
    state: KeyState,
    admission: KeyAdmission,
    lifecycle: KeyBackendLifecycle,
) -> KeyBinding {
    key_binding_with(
        key,
        binding,
        state,
        admission,
        lifecycle,
        KeyCapability::EnvelopeWrapping,
    )
}

pub(super) fn key_binding_with(
    key: &KeyRef,
    binding: &AuthenticatedBinding,
    state: KeyState,
    admission: KeyAdmission,
    lifecycle: KeyBackendLifecycle,
    capability: KeyCapability,
) -> KeyBinding {
    KeyBinding::new(
        key.clone(),
        binding.tenant().clone(),
        binding.purpose().clone(),
        state,
        admission,
        lifecycle,
        vec![capability],
    )
}

#[derive(Clone, Default)]
pub(super) struct TestView {
    inner: Arc<Mutex<BTreeMap<KeyRef, KeyBinding>>>,
}

impl TestView {
    pub(super) fn set(&self, binding: KeyBinding) -> Result<(), Box<dyn std::error::Error>> {
        self.inner
            .lock()
            .map_err(|_| "view lock")?
            .insert(binding.key_ref().clone(), binding);
        Ok(())
    }
}

impl KeyAdmissionView for TestView {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        self.inner
            .lock()
            .map_err(|_| KeyOperationError::InternalFailure)?
            .get(key)
            .cloned()
            .ok_or(KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied))
    }
}

pub(super) fn active_view() -> Result<TestView, Box<dyn std::error::Error>> {
    let view = TestView::default();
    view.set(key_binding(
        &KeyRef::new("key")?,
        &binding()?,
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    ))?;
    Ok(view)
}

pub(super) fn backend(
    address: &str,
    view: TestView,
) -> Result<OpenBaoTransit<reqwest::Client, TestView>, Box<dyn std::error::Error>> {
    let mut backend = OpenBaoTransit::with_http(
        no_redirect_client()?,
        Url::parse(address)?,
        Zeroizing::new("test-token".into()),
        Duration::from_millis(100),
        view,
    )?;
    backend.bind_key(KeyRef::new("key")?, "transit".into(), "sealing".into())?;
    Ok(backend)
}

#[tokio::test]
async fn classification_uses_status_not_response_strings() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let backend = backend(&server.uri(), active_view()?)?;
    let key = KeyRef::new("key")?;
    for (status, expected) in [
        (403, KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)),
        (404, KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)),
        (429, KeyOperationError::ProviderThrottled),
        (500, KeyOperationError::ProviderUnavailable),
        (503, KeyOperationError::ProviderUnavailable),
        (502, KeyOperationError::ProviderUnavailable),
        (401, KeyOperationError::InternalFailure),
        (418, KeyOperationError::InternalFailure),
        (302, KeyOperationError::InternalFailure),
        (400, KeyOperationError::InternalFailure),
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(serde_json::json!({"errors": ["encryption key not found"]})),
            )
            .mount(&server)
            .await;
        let error = backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding()?)
            .await
            .err()
            .ok_or("expected failure")?;
        assert_eq!(error.category(), expected);
    }
    server.reset().await;
    Mock::given(path("/v1/transit/decrypt/sealing"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, b"vault:v1:opaque".to_vec())?;
    assert_eq!(
        backend
            .unwrap_dek(&key, &wrapped, &binding()?)
            .await
            .err()
            .ok_or("expected failure")?
            .category(),
        KeyOperationError::IntegrityFailure
    );
    Ok(())
}

#[tokio::test]
async fn timeout_and_malformed_responses() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let backend = backend(&server.uri(), active_view()?)?;
    let key = KeyRef::new("key")?;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;
    assert_eq!(
        backend
            .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding()?)
            .await
            .err()
            .ok_or("expected failure")?
            .category(),
        KeyOperationError::ProviderUnavailable
    );
    for response in [
        "broken",
        "{}",
        r#"{"data":{}}"#,
        r#"{"data":"sensitive-test-marker"}"#,
        r#"{"data":{"plaintext":"!"}}"#,
        r#"{"data":{"plaintext":"AA=="}}"#,
    ] {
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(response))
            .mount(&server)
            .await;
        let wrapped = WrappedDek::new(MaterialSuite::Dek32V1, 1, b"vault:v1:x".to_vec())?;
        let error = backend
            .unwrap_dek(&key, &wrapped, &binding()?)
            .await
            .err()
            .ok_or("expected failure")?;
        assert_eq!(error.category(), KeyOperationError::InternalFailure);
        assert!(!format!("{error:?}").contains("sensitive-test-marker"));
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            assert!(!format!("{cause}").contains("sensitive-test-marker"));
            source = cause.source();
        }
    }
    Ok(())
}

#[tokio::test]
async fn wire_contract_uses_exact_key_and_authenticated_binding() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let backend = backend(&server.uri(), active_view()?)?;
    let key = KeyRef::new("key")?;
    Mock::given(path("/v1/transit/encrypt/sealing"))
        .and(body_partial_json(serde_json::json!({
            "associated_data": STANDARD.encode(binding()?.canonical_bytes()),
            "plaintext": STANDARD.encode([42; 32]),
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {"ciphertext": "vault:v1:opaque"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let wrapped = backend
        .wrap_dek(&key, Dek::new(Zeroizing::new(vec![42; 32]))?, &binding()?)
        .await?;
    assert_eq!(wrapped.suite(), MaterialSuite::Dek32V1);
    assert_eq!(wrapped.format_version(), 1);
    assert_eq!(wrapped.adapter_payload(), b"vault:v1:opaque");
    let requests = server.received_requests().await.ok_or("missing requests")?;
    let json: serde_json::Value = serde_json::from_slice(&requests[0].body)?;
    assert!(json.get("context").is_none());
    assert!(json.get("key_type").is_none());

    server.reset().await;
    Mock::given(path("/v1/transit/decrypt/sealing"))
        .and(body_partial_json(serde_json::json!({
            "associated_data": STANDARD.encode(binding()?.canonical_bytes()),
            "ciphertext": "vault:v1:opaque",
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"data": {"plaintext": STANDARD.encode([42; 32])}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let opened = backend.unwrap_dek(&key, &wrapped, &binding()?).await?;
    assert_eq!(opened.expose(), &[42; 32]);
    Ok(())
}

#[tokio::test]
async fn redirects_are_not_followed_so_the_token_stays_with_openbao() -> Result<(), Box<dyn std::error::Error>> {
    let elsewhere = MockServer::start().await;
    let server = MockServer::start().await;
    let backend = backend(&server.uri(), active_view()?)?;
    let key = KeyRef::new("key")?;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/v1/transit/encrypt/sealing", elsewhere.uri())),
        )
        .mount(&server)
        .await;
    let error = backend
        .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding()?)
        .await
        .err()
        .ok_or("expected failure")?;
    assert_eq!(error.category(), KeyOperationError::InternalFailure);
    assert!(
        elsewhere
            .received_requests()
            .await
            .ok_or("missing requests")?
            .is_empty()
    );
    let requests = server.received_requests().await.ok_or("missing requests")?;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]
            .headers
            .get("X-Vault-Token")
            .and_then(|value| value.to_str().ok()),
        Some("test-token")
    );
    Ok(())
}

#[tokio::test]
async fn diagnostics_do_not_expose_the_token_or_plaintext() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let backend = backend(&server.uri(), active_view()?)?;
    let key = KeyRef::new("key")?;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("test-token"))
        .mount(&server)
        .await;
    let dek = Dek::new(Zeroizing::new(vec![7; 32]))?;
    let encoded = STANDARD.encode(dek.expose());
    let error = backend
        .wrap_dek(&key, dek, &binding()?)
        .await
        .err()
        .ok_or("expected failure")?;
    let debug = format!("{backend:?}");
    let rendered = format!("{error:?}{error}");
    assert!(!debug.contains("test-token"));
    assert!(!rendered.contains("test-token"));
    assert!(!rendered.contains(&encoded));
    Ok(())
}

#[tokio::test]
async fn mount_validation_requires_upsert_disabled() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let backend = backend(&server.uri(), active_view()?)?;
    for (body, expected) in [
        (serde_json::json!({"data": {"disable_upsert": true}}), true),
        (serde_json::json!({"data": {"disable_upsert": false}}), false),
        (serde_json::json!({"data": {}}), false),
    ] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/v1/transit/config/keys"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        assert_eq!(backend.validate_mount("transit").await.is_ok(), expected);
    }
    server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    assert!(matches!(
        backend.validate_mount("transit").await,
        Err(MountError::Provider(KeyOperationError::KeyUseDenied(
            KeyUseDenialReason::ProviderDenied
        )))
    ));
    Ok(())
}
