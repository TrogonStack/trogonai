mod support;

use support::*;
use trogon_sandbox_contract::{LeaseId, ProviderCleanupResponse, ProviderKind};
use trogon_sandbox_instabox_worker::InstaboxProviderError;
use trogon_sandbox_protocol::Provider;

const REFUSED: [(&str, &str); 6] = [
    ("/spec/privileged", "true"),
    (
        "/spec/network_policy",
        r#"{"user_defined": {"rules": [], "allow_ranges": [], "deny_ranges": [], "opaque_tunnels": "refuse"}}"#,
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
        let request = request_with(|wire| {
            if let Some(slot) = wire.pointer_mut(pointer) {
                *slot = replacement;
            } else if let Some((parent, key)) = pointer.rsplit_once('/')
                && let Some(object) = wire.pointer_mut(parent).and_then(serde_json::Value::as_object_mut)
            {
                object.insert(key.to_owned(), replacement);
            }
        })
        .map_err(|error| format!("invalid refusal fixture at {pointer}: {error}"))?;
        let result = env.provider.lease(&request, &LeaseId::new(format!("l{index}"))).await;
        assert_eq!(env.provider.kind(), ProviderKind::Instabox);
        assert!(result.is_err(), "case {index} should be refused");
    }
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn refuses_a_required_cpu_time_limit_before_creating() -> TestResult {
    let env = Env::start().await?;
    let mut request = request_json();
    request["required_capabilities"]["needs_cpu_time_limit"] = true.into();
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request)?;
    let result = env.provider.lease_dispatch(&payload).await;
    assert!(matches!(result, Err(InstaboxProviderError::Rejected(_))));
    assert_eq!(env.fake.count("POST", "/v1/machines"), 0);
    Ok(())
}

#[tokio::test]
async fn rollback_keeps_a_machine_that_failed_deletion_available_for_cleanup() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| {
        state.fail_create_operation = true;
        state.delete_status = Some(503);
    });
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    assert!(env.provider.lease_dispatch(&payload).await.is_err());
    assert_eq!(env.fake.machines().len(), 1);

    let env = env.restarted()?;
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "purge")?;
    assert!(matches!(
        env.provider.cleanup_dispatch(&cleanup).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    env.fake.with(|state| {
        state.delete_status = None;
        state.fail_delete_operation = true;
    });
    assert!(matches!(
        env.provider.cleanup_dispatch(&cleanup).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    env.fake.with(|state| state.fail_delete_operation = false);
    assert!(matches!(
        env.provider.cleanup_dispatch(&cleanup).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn cleanup_retries_a_create_that_became_visible_after_the_error() -> TestResult {
    let env = Env::start().await?;
    env.fake.with(|state| state.defer_created_machine = true);
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    assert!(env.provider.lease_dispatch(&payload).await.is_err());
    assert!(env.fake.machines().is_empty());

    let env = env.restarted()?;
    let cleanup = cleanup_request(&env, "lease-1", "attempt-1", "purge")?;
    assert!(matches!(
        env.provider.shutdown().await,
        Err(InstaboxProviderError::Ambiguous)
    ));
    assert!(matches!(
        env.provider.cleanup_dispatch(&cleanup).await,
        ProviderCleanupResponse::Failed { .. }
    ));

    env.fake.with(|state| {
        if let Some(machine) = state.deferred_machine.take() {
            state.machines.push(machine);
        }
    });
    assert_eq!(env.fake.machines().len(), 1);
    assert!(matches!(
        env.provider.cleanup_dispatch(&cleanup).await,
        ProviderCleanupResponse::Cleaned { .. }
    ));
    assert!(env.fake.machines().is_empty());
    assert_eq!(env.fake.count("POST", "/v1/machines"), 1);
    let calls = env.fake.calls();
    let create = calls
        .iter()
        .find(|call| call.method == "POST" && call.path == "/v1/machines")
        .ok_or("missing create call")?;
    let owner = create.body["metadata"]["trogon_owner"]
        .as_str()
        .ok_or("missing owner")?;
    let name = create.body["name"].as_str().ok_or("missing machine name")?;
    let owner_filter = format!("trogon_owner:{owner}");
    let exact_create = [owner_filter.clone(), format!("trogon_name:{name}")];
    let exact_attempt = [
        owner_filter,
        "trogon_dispatch_attempt:attempt-1".to_owned(),
        "trogon_lease:lease-1".to_owned(),
    ];
    assert!(calls.iter().any(|call| call.metadata_filters == exact_create));
    assert!(calls.iter().any(|call| call.metadata_filters == exact_attempt));
    Ok(())
}

#[tokio::test]
async fn shutdown_checks_durable_machine_ids_missing_from_the_list() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    env.provider.lease_dispatch(&payload).await?;
    let env = env.restarted()?;
    env.fake.with(|state| state.omit_machines_from_list = true);

    env.provider.shutdown().await?;
    assert!(env.fake.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn shutdown_refuses_to_delete_a_known_machine_with_a_foreign_owner() -> TestResult {
    let env = Env::start().await?;
    let payload = dispatch_payload(&env, "lease-1", Some("attempt-1"), request_json())?;
    env.provider.lease_dispatch(&payload).await?;
    let env = env.restarted()?;
    env.fake.with(|state| {
        if let Some(machine) = state.machines.first_mut() {
            machine["metadata"]["trogon_owner"] = "other-worker".into();
        }
    });

    assert!(matches!(
        env.provider.shutdown().await,
        Err(InstaboxProviderError::Foreign(_))
    ));
    assert_eq!(env.fake.machines().len(), 1);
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
