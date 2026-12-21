use serde_json::json;
use wiremock::MockServer;

use super::tests::{dispatch, provider};
use super::*;

fn with_env(provider: &Provider, env: serde_json::Value) -> anyhow::Result<ProviderDispatchPayload> {
    let mut payload = dispatch(provider)?;
    let mut wire = serde_json::to_value(&payload.request.spec)?;
    wire["env"] = env;
    payload.request.spec = serde_json::from_value(wire)?;
    Ok(payload)
}

#[tokio::test]
async fn a_vault_binding_lease_is_refused_before_any_celesto_call() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let payload = with_env(
        &provider,
        json!({"TROGON_VAULT_SESSION_ID": "session-1", "TROGON_VAULT_INJECT_HOSTS": "api.example.com"}),
    )?;

    let refused = provider.dispatch(payload).await;

    assert!(
        matches!(&refused, Err(ProviderError::VaultBindingUnsupported(_))),
        "{refused:?}"
    );
    assert!(server.received_requests().await.unwrap_or_default().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lease_without_the_vault_keys_is_not_refused_by_the_guard() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;

    let accepted = provider.validate(&dispatch(&provider)?);

    assert!(accepted.is_ok(), "{accepted:?}");
    Ok(())
}
