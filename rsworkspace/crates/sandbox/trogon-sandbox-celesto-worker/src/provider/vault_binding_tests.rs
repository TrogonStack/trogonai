use serde_json::json;
use wiremock::MockServer;

use super::tests::{dispatch, provider};
use super::*;

fn with_binding(provider: &Provider, binding: serde_json::Value) -> anyhow::Result<ProviderDispatchPayload> {
    let mut payload = dispatch(provider)?;
    let mut wire = serde_json::to_value(&payload.request.spec)?;
    wire["vault_binding"] = binding;
    wire["network_policy"] =
        json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}});
    payload.request.spec = serde_json::from_value(wire)?;
    Ok(payload)
}

#[tokio::test]
async fn a_vault_binding_lease_is_refused_before_any_celesto_call() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;
    let payload = with_binding(
        &provider,
        json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]}),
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
async fn a_lease_without_a_vault_binding_is_not_refused_by_the_guard() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let provider = provider(&server, state.path())?;

    let accepted = provider.validate(&dispatch(&provider)?);

    assert!(accepted.is_ok(), "{accepted:?}");
    Ok(())
}
