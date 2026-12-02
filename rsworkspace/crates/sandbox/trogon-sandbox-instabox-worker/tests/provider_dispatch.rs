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
    ("/spec/image/reference/repository", r#""other-template""#),
    ("/ttl_seconds", "0"),
];

fn lifecycle_calls(env: &Env) -> Vec<support::Call> {
    env.fake
        .calls()
        .into_iter()
        .filter(|call| {
            (call.method == "POST" && call.path == "/v1/machines")
                || (call.method == "POST" && call.path.ends_with("/suspend"))
                || (call.method == "POST" && call.path.ends_with("/resume"))
                || (call.method == "DELETE" && call.path.starts_with("/v1/machines/"))
        })
        .collect()
}

#[tokio::test]
async fn refuses_what_instabox_cannot_honor() -> TestResult {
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
        assert_eq!(env.provider.kind(), ProviderKind::Instabox);
        assert!(result.is_err(), "case {index} should be refused");
    }
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn dispatch_without_a_target_leases_directly() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", None, request_json())?;
    assert!(env.provider.lease_dispatch(&payload).await.is_ok());
    assert_eq!(env.fake.machines().len(), 1);
    Ok(())
}

#[tokio::test]
async fn dispatch_creates_once_for_a_repeated_attempt() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    let _ = env.provider.lease_dispatch(&payload).await;
    let _ = env.provider.lease_dispatch(&payload).await;
    assert_eq!(env.fake.machines().len(), 1);
    let keys = env.fake.idempotency_keys("POST", "/v1/machines");
    assert!(!keys.is_empty());
    assert!(keys.iter().all(|key| key == &keys[0]), "{keys:?}");
    Ok(())
}

#[tokio::test]
async fn cleanup_destroys_the_attempt_machine() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    env.provider.lease_dispatch(&payload).await?;
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "purge")?;
    env.provider.cleanup_dispatch(&cleanup).await;
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn cleanup_of_an_unknown_attempt_does_not_touch_other_machines() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    let _ = env.provider.lease_dispatch(&payload).await;
    let cleanup = cleanup_request(&env, "lease-2", "attempt-2", "purge")?;
    env.provider.cleanup_dispatch(&cleanup).await;
    assert_eq!(env.fake.machines().len(), 1);
    Ok(())
}

#[tokio::test]
async fn lifecycle_mutations_carry_bounded_printable_idempotency_keys() -> TestResult {
    let env = Env::start().await?;
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    env.provider.pause(&lease).await?;
    env.provider.resume(&lease).await?;
    env.provider.release(&lease).await?;

    let calls = lifecycle_calls(&env);
    assert!(calls.len() >= 4, "{}", calls.len());
    for call in calls {
        let key = call
            .idempotency_key
            .ok_or_else(|| format!("{} {} had no Idempotency-Key", call.method, call.path))?;
        assert!(!key.is_empty() && key.len() <= 200, "{key:?}");
        assert!(key.bytes().all(|byte| (0x21..=0x7e).contains(&byte)), "{key:?}");
    }
    Ok(())
}
