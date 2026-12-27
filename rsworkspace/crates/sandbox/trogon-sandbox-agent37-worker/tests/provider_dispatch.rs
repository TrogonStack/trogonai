mod support;

use support::*;
use trogon_sandbox_contract::{LeaseId, ProviderKind};
use trogon_sandbox_protocol::Provider;

const REFUSED: [(&str, &str); 6] = [
    ("/spec/privileged", r#""allowed""#),
    (
        "/spec/network_policy",
        r#"{"user_defined": {"rules": [], "allow_ranges": [], "deny_ranges": [], "opaque_tunnels": "deny"}}"#,
    ),
    ("/spec/working_dir", r#""relative""#),
    ("/spec/working_dir", r#""/""#),
    ("/spec/image/reference/repository", r#""other-image""#),
    ("/ttl_seconds", "0"),
];

#[tokio::test]
async fn refuses_what_agent37_cannot_honor() -> TestResult {
    let env = Env::start().await?;
    for (index, (pointer, value)) in REFUSED.iter().enumerate() {
        let replacement: serde_json::Value = serde_json::from_str(value)?;
        let Ok(request) = request_with(|wire| {
            if let Some(slot) = wire.pointer_mut(pointer) {
                *slot = replacement;
            } else if let Some((parent, key)) = pointer.rsplit_once('/')
                && let Some(object) = wire.pointer_mut(parent).and_then(serde_json::Value::as_object_mut)
            {
                object.insert(key.to_owned(), replacement);
            }
        }) else {
            continue;
        };
        let result = env.provider.lease(&request, &LeaseId::new(format!("l{index}"))).await;
        assert!(env.provider.kind() == ProviderKind::Agent37);
        assert!(result.is_err(), "case {index} should be refused");
    }
    assert!(env.fake.instances().is_empty());
    Ok(())
}

#[tokio::test]
async fn dispatch_without_a_target_leases_directly() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", None, request_json())?;
    assert!(env.provider.lease_dispatch(&payload).await.is_ok());
    assert_eq!(env.fake.instances().len(), 1);
    Ok(())
}

#[tokio::test]
async fn dispatch_creates_once_for_a_repeated_attempt() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    let _ = env.provider.lease_dispatch(&payload).await;
    let _ = env.provider.lease_dispatch(&payload).await;
    assert_eq!(env.fake.instances().len(), 1);
    Ok(())
}

#[tokio::test]
async fn cleanup_destroys_the_attempt_instance() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    env.provider.lease_dispatch(&payload).await?;
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "purge")?;
    env.provider.cleanup_dispatch(&cleanup).await;
    assert!(env.fake.instances().is_empty());
    Ok(())
}

#[tokio::test]
async fn cleanup_of_an_unknown_attempt_does_not_touch_other_instances() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    let _ = env.provider.lease_dispatch(&payload).await;
    let cleanup = cleanup_request(&env, "lease-2", "attempt-2", "purge")?;
    env.provider.cleanup_dispatch(&cleanup).await;
    assert_eq!(env.fake.instances().len(), 1);
    Ok(())
}

fn with_vault_binding(wire: &mut serde_json::Value) {
    wire["spec"]["vault_binding"] = serde_json::json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]});
    wire["spec"]["network_policy"] = serde_json::json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}});
}

#[tokio::test]
async fn refuses_a_vault_binding_lease_before_any_backend_call() -> TestResult {
    let env = Env::start().await?;
    let request = request_with(with_vault_binding)?;
    let result = env.provider.lease(&request, &LeaseId::new("lease-vault")).await;
    assert!(matches!(
        result,
        Err(trogon_sandbox_protocol::ProviderError::VaultBindingUnsupported(_))
    ));
    assert!(env.fake.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn refuses_a_targeted_vault_binding_lease_before_any_backend_call() -> TestResult {
    let env = Env::start().await?;
    let mut wire = request_json();
    with_vault_binding(&mut wire);
    let payload = dispatch_payload(&env, "lease-vault", Some("attempt-vault"), wire)?;
    assert!(env.provider.lease_dispatch(&payload).await.is_err());
    assert!(env.fake.calls().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_lease_without_a_vault_binding_is_not_refused_by_the_guard() -> TestResult {
    let env = Env::start().await?;
    let request = request_with(|wire| wire["spec"]["env"] = serde_json::json!({"PLAIN": "value"}))?;
    env.provider.lease(&request, &LeaseId::new("lease-plain")).await?;
    Ok(())
}
