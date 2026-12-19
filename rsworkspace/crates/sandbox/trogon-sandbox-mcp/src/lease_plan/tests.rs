use serde_json::json;
use trogon_sandbox_contract::{ProviderKind, TenantId};

use super::{build, check_tenant, named_providers};
use crate::inputs::lease_inputs::LeaseInput;
use crate::testing::TestResult;
use crate::tool_error::ToolError;

fn input(value: serde_json::Value) -> Result<LeaseInput, serde_json::Error> {
    serde_json::from_value(value)
}

fn request(value: serde_json::Value) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let tenant: TenantId = "acme".parse()?;
    let mut request = build(input(value)?, &tenant)?;
    request.provider_pref = vec![ProviderKind::Mock];
    Ok(serde_json::to_value(request)?)
}

#[test]
fn an_image_alone_is_a_complete_request() -> TestResult {
    let request = request(json!({"image": "python:3-slim"}))?;
    assert_eq!(request["tenant"], json!("acme"));
    assert_eq!(request["provider_pref"], json!(["mock"]));
    assert_eq!(request["ttl_seconds"], json!(600));
    assert_eq!(request["spec"]["cpu_seconds"], json!(300));
    assert_eq!(request["spec"]["memory_mib"], json!(512));
    assert_eq!(request["spec"]["workspace"], json!({"empty": {}}));
    assert_eq!(request["spec"]["image"]["kind"], json!("registry"));
    assert_eq!(request["spec"]["image"]["reference"]["repository"], json!("python"));
    assert_eq!(request["spec"]["image"]["reference"]["tag"], json!("3-slim"));
    Ok(())
}

#[test]
fn each_call_gets_its_own_idempotency_key_unless_the_caller_names_one() -> TestResult {
    let first = request(json!({"image": "alpine"}))?;
    let second = request(json!({"image": "alpine"}))?;
    assert_ne!(first["idempotency_key"], second["idempotency_key"]);
    let named = request(json!({"image": "alpine", "idempotency_key": "mine-1"}))?;
    assert_eq!(named["idempotency_key"], json!("mine-1"));
    Ok(())
}

#[test]
fn the_caller_overrides_the_defaults() -> TestResult {
    let request = request(json!({
        "image": "alpine",
        "ttl_seconds": 60,
        "cpu_seconds": 10,
        "memory_mib": 128,
        "env": {"A": "1"},
        "tags": {"team": "x"},
        "spec": {"network_policy": "deny_all", "workspace": {"empty": {}}},
    }))?;
    assert_eq!(request["ttl_seconds"], json!(60));
    assert_eq!(request["spec"]["cpu_seconds"], json!(10));
    assert_eq!(request["spec"]["memory_mib"], json!(128));
    assert_eq!(request["spec"]["env"], json!({"A": "1"}));
    assert_eq!(request["spec"]["network_policy"], json!("deny_all"));
    assert_eq!(request["tags"], json!({"team": "x"}));
    Ok(())
}

#[test]
fn the_image_shorthand_asks_for_a_worker_that_boots_containers() -> TestResult {
    let plain = request(json!({"image": "python:3-slim"}))?;
    assert_eq!(plain["required_capabilities"]["image_kind"], json!("container"));
    let with_needs = request(json!({"image": "alpine", "required_capabilities": {"needs_browser": true}}))?;
    assert_eq!(with_needs["required_capabilities"]["image_kind"], json!("container"));
    assert_eq!(with_needs["required_capabilities"]["needs_browser"], json!(true));
    let wasm = request(json!({"image": "js", "required_capabilities": {"image_kind": "wasm_component"}}))?;
    assert_eq!(wasm["required_capabilities"]["image_kind"], json!("wasm_component"));
    Ok(())
}

#[test]
fn a_registry_image_can_come_from_spec_alone() -> TestResult {
    let request = request(json!({
        "spec": {"image": {"kind": "registry", "reference": {"registry": "", "repository": "ubuntu"}}},
    }))?;
    assert_eq!(request["spec"]["image"]["reference"]["repository"], json!("ubuntu"));
    Ok(())
}

#[test]
fn a_missing_image_says_what_to_set() -> TestResult {
    let tenant: TenantId = "acme".parse()?;
    let error = build(input(json!({}))?, &tenant).err().ok_or("accepted")?;
    assert!(matches!(error, ToolError::Rejected { field: "image", .. }), "{error}");
    Ok(())
}

#[test]
fn a_field_set_twice_is_refused() -> TestResult {
    let tenant: TenantId = "acme".parse()?;
    let both = input(json!({"image": "alpine", "memory_mib": 1, "spec": {"memory_mib": 2}}))?;
    let error = build(both, &tenant).err().ok_or("accepted")?;
    assert!(matches!(error, ToolError::Rejected { field: "spec", .. }), "{error}");
    Ok(())
}

#[test]
fn the_servers_own_tenant_may_be_repeated() -> TestResult {
    let request = request(json!({"image": "alpine", "tenant": "acme"}))?;
    assert_eq!(request["tenant"], json!("acme"));
    Ok(())
}

#[test]
fn another_tenant_is_refused_and_named() -> TestResult {
    let tenant: TenantId = "acme".parse()?;
    let other = input(json!({"image": "alpine", "tenant": "other"}))?;
    let error = check_tenant(&other, &tenant).err().ok_or("accepted")?;
    let ToolError::Rejected {
        field: "tenant",
        message,
    } = error
    else {
        return Err("not a tenant refusal".into());
    };
    assert_eq!(
        message,
        "this server serves tenant `acme`, not `other`; leave `tenant` out"
    );
    assert!(check_tenant(&input(json!({"image": "alpine", "tenant": "acme"}))?, &tenant).is_ok());
    assert!(check_tenant(&input(json!({"image": "alpine"}))?, &tenant).is_ok());
    Ok(())
}

#[test]
fn provider_names_are_checked_before_anything_is_sent() -> TestResult {
    let named = input(json!({"provider_pref": ["docker", "mock"]}))?;
    assert_eq!(
        named_providers(&named)?,
        Some(vec![ProviderKind::LocalDocker, ProviderKind::Mock])
    );
    assert_eq!(named_providers(&input(json!({}))?)?, None);
    assert!(named_providers(&input(json!({"provider_pref": ["oci"]}))?).is_err());
    Ok(())
}
