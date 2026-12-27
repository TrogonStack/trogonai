use serde_json::{Value, json};
use trogon_sandbox_contract::{SandboxSpec, SandboxSpecError, VaultBinding, VaultSessionId};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn lease() -> Value {
    json!({
        "image": { "kind": "registry", "reference": { "registry": "ghcr.io", "repository": "acme/app" } },
        "workspace": { "empty": {} },
        "cpu_seconds": 10,
        "memory_mib": 512,
        "vault_binding": {"session_id":"test-session", "inject_hosts":["api.example.com:443"]},
        "network_policy": {"user_defined":{
            "rules":[{"domain":"*.example.com:443"}], "allow_ranges":[], "deny_ranges":[],
            "denied_domains":["private.example.com"]
        }}
    })
}

#[test]
fn the_lease_round_trips_without_exposing_vault_settings_to_the_workload() -> TestResult {
    let wire = lease();
    let spec: SandboxSpec = serde_json::from_value(wire.clone())?;
    assert!(spec.env().is_empty());
    assert_eq!(
        spec.vault_binding().ok_or("missing binding")?.session_id.as_str(),
        "test-session"
    );
    assert!(!format!("{spec:?}").contains("test-session"));
    assert_eq!(serde_json::to_value(&spec)?["vault_binding"], wire["vault_binding"]);
    assert_eq!(SandboxSpec::new(spec.clone().into_parts())?, spec);
    let mut parts = spec.into_parts();
    parts.vault_binding = None;
    assert!(
        serde_json::to_value(SandboxSpec::new(parts)?)?
            .get("vault_binding")
            .is_none()
    );
    Ok(())
}

#[test]
fn rejects_incomplete_or_invalid_runtime_bindings() {
    for malformed in [
        json!({"session_id":"a"}),
        json!({"inject_hosts":["example.com"]}),
        json!({"session_id":"a","inject_hosts":[]}),
        json!({"session_id":"a","inject_hosts":["*"]}),
        json!({"session_id":"a","inject_hosts":["example.com,other.example"]}),
        json!({"session_id":"a","inject_hosts":["example.com"],"unexpected":true}),
    ] {
        assert!(serde_json::from_value::<VaultBinding>(malformed).is_err());
    }
    for invalid in ["", "  ", "bad\0session", "a\nb", &"a".repeat(129)] {
        assert!(VaultSessionId::new(invalid).is_err());
        assert!(serde_json::from_value::<VaultSessionId>(json!(invalid)).is_err());
    }
    assert!(VaultSessionId::new("a".repeat(128)).is_ok());
}

#[test]
fn the_binding_cannot_widen_the_lease_policy() -> TestResult {
    for outside in [
        "other.test",
        "api.example.com",
        "api.example.com:444",
        "private.example.com:443",
    ] {
        let mut wire = lease();
        wire["vault_binding"]["inject_hosts"] = json!([outside]);
        assert!(serde_json::from_value::<SandboxSpec>(wire).is_err());
    }
    let spec: SandboxSpec = serde_json::from_value(lease())?;
    let mut parts = spec.into_parts();
    parts.network_policy = None;
    assert_eq!(SandboxSpec::new(parts), Err(SandboxSpecError::VaultNeedsPolicy));
    Ok(())
}

#[test]
fn retired_vault_keys_are_refused_with_or_without_a_binding() -> TestResult {
    let spec: SandboxSpec = serde_json::from_value(lease())?;
    for key in [
        "TROGON_VAULT_SESSION_ID",
        "TROGON_VAULT_INJECT_HOSTS",
        "trogon_vault_session_id",
    ] {
        let mut parts = spec.clone().into_parts();
        parts.env.insert(key.to_owned(), String::new());
        assert_eq!(SandboxSpec::new(parts.clone()), Err(SandboxSpecError::LegacyVaultKey));
        parts.vault_binding = None;
        assert_eq!(SandboxSpec::new(parts), Err(SandboxSpecError::LegacyVaultKey));
    }
    Ok(())
}
