use testcontainers_modules::testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_nats::test_support::{published_port, start_tied};

use super::*;
use trogon_key_management::test_support::check_wrapping_conformance;

#[tokio::test]
async fn real_openbao_conformance() -> Result<(), Box<dyn std::error::Error>> {
    let container = start_tied(|| {
        GenericImage::new("openbao/openbao", "2.6.2")
            .with_exposed_port(8200.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Root Token:"))
            .with_env_var("BAO_DEV_ROOT_TOKEN_ID", "test-token")
            .with_cmd(["server", "-dev", "-dev-listen-address=0.0.0.0:8200"])
    })
    .await?;
    let address = format!(
        "http://{}:{}",
        container.get_host().await?,
        published_port(&container, 8200).await
    );
    let token = Zeroizing::new("test-token".to_owned());
    let client = no_redirect_client()?;
    let health: serde_json::Value = client
        .get(format!("{address}/v1/sys/health"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(health["version"], "2.6.2");
    client
        .post(format!("{address}/v1/sys/mounts/km-conformance"))
        .header("X-Vault-Token", token.as_str())
        .json(&serde_json::json!({"type": "transit"}))
        .send()
        .await?
        .error_for_status()?;
    client
        .post(format!("{address}/v1/km-conformance/config/keys"))
        .header("X-Vault-Token", token.as_str())
        .json(&serde_json::json!({"disable_upsert": true}))
        .send()
        .await?
        .error_for_status()?;
    for name in ["sealing", "other"] {
        client
            .post(format!("{address}/v1/km-conformance/keys/{name}"))
            .header("X-Vault-Token", token.as_str())
            .json(&serde_json::json!({"type": "aes256-gcm96"}))
            .send()
            .await?
            .error_for_status()?;
    }

    let key = KeyRef::new("key")?;
    let other_key = KeyRef::new("other-key")?;
    let binding = binding()?;
    let view = TestView::default();
    view.set(key_binding(
        &key,
        &binding,
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    ))?;
    view.set(key_binding(
        &other_key,
        &binding,
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
    ))?;
    let mut backend = OpenBaoTransit::new(Url::parse(&address)?, token.clone(), Duration::from_secs(5), view)?;
    backend.bind_key(key.clone(), "km-conformance".into(), "sealing".into())?;
    backend.bind_key(other_key.clone(), "km-conformance".into(), "other".into())?;
    backend.validate_mount("km-conformance").await?;

    let result = check_wrapping_conformance(
        &backend,
        &key,
        &other_key,
        &binding,
        &other_binding()?,
        AdapterError::category,
    )
    .await;
    if result.is_ok() {
        client
            .post(format!("{address}/v1/km-conformance/keys/sealing/config"))
            .header("X-Vault-Token", token.as_str())
            .json(&serde_json::json!({"deletion_allowed": true}))
            .send()
            .await?
            .error_for_status()?;
        client
            .delete(format!("{address}/v1/km-conformance/keys/sealing"))
            .header("X-Vault-Token", token.as_str())
            .send()
            .await?
            .error_for_status()?;
        assert!(
            backend
                .wrap_dek(&key, Dek::new(Zeroizing::new(vec![0; 32]))?, &binding)
                .await
                .is_err()
        );
        assert_eq!(
            client
                .get(format!("{address}/v1/km-conformance/keys/sealing"))
                .header("X-Vault-Token", token.as_str())
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let cleanup = client
        .delete(format!("{address}/v1/sys/mounts/km-conformance"))
        .header("X-Vault-Token", token.as_str())
        .send()
        .await?
        .error_for_status();
    result?;
    cleanup?;
    Ok(())
}
