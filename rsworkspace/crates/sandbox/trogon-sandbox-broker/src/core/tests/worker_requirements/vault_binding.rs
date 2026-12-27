use super::*;
use crate::core::capability_inference::infer_capability_requirements;
use serde_json::json;

fn vault_request() -> anyhow::Result<LeaseRequest> {
    let binding =
        serde_json::from_value(serde_json::json!({"session_id": "session-1", "inject_hosts": ["api.example.com"]}))?;
    let policy = serde_json::from_value(
        serde_json::json!({"user_defined": {"rules": [{"domain":"api.example.com"}], "allow_ranges": [], "deny_ranges": []}}),
    )?;
    edit_request_spec(make_request(vec![ProviderKind::Modal])?, |parts| {
        parts.vault_binding = Some(binding);
        parts.network_policy = Some(policy);
    })
}

#[test]
fn a_vault_binding_infers_secret_substitution_and_tls_interception() -> TestResult {
    let req = vault_request()?;
    let inferred = infer_capability_requirements(&req).ok_or("requirement inferred")?;
    assert!(inferred.needs_secret_substitution.is_required());
    assert!(inferred.needs_tls_intercept.is_required());
    let cleared = edit_request_spec(req, |parts| {
        parts.vault_binding = None;
        parts.network_policy = None;
    })?;
    assert_eq!(infer_capability_requirements(&cleared), None);
    Ok(())
}

#[tokio::test]
async fn a_vault_binding_lease_is_refused_when_no_worker_substitutes_secrets() -> TestResult {
    let registry = thirty_second_registry();
    let mut profile = default_capability_profile();
    profile.provider = ProviderKind::Modal;
    profile.isolation.supports_secret_substitution = CapabilitySupport::Unsupported;
    inject_worker(&registry, "modal-w1", ProviderKind::Modal, profile).await?;
    let core = make_core_with_registry(mock_provider_response()?, registry, true)?;
    let req = vault_request()?;
    let requirements = unsatisfied(core.handle_lease_request(req).await)?;
    assert!(requirements.needs_secret_substitution.is_required());
    Ok(())
}

#[tokio::test]
async fn vault_binding_cannot_change_on_reconnect_or_be_duplicated_by_a_fork() -> TestResult {
    let mut request = vault_request()?;
    request.name = Some(LeaseName::new("vault-holder")?);
    let core = make_core(mock_provider_response()?)?;
    let mut record = running_source_record(&request.tenant, &LeaseId::new("vault-holder"))?;
    record.spec = request.spec.clone();
    record.provider = ProviderKind::Modal;
    core.active_leases.put(&record).await?;
    core.named_leases
        .set(&request.tenant, "vault-holder", &record.lease_id)
        .await?;
    for replacement in [
        json!(null),
        json!({"session_id":"other","inject_hosts":["api.example.com"]}),
        json!({"session_id":"session-1","inject_hosts":["api.example.com:443"]}),
    ] {
        let binding = serde_json::from_value(replacement)?;
        let retry = edit_request_spec(request.clone(), |parts| parts.vault_binding = binding)?;
        assert!(matches!(
            core.handle_lease_request(retry).await,
            LeaseResponse::Denied(LeaseError::InvalidSpec { reason }) if reason.contains("vault binding")
        ));
    }
    assert!(matches!(
        core.handle_lease_request(request).await,
        LeaseResponse::Granted(grant) if grant.lease_id == record.lease_id
    ));
    assert!(matches!(
        core.handle_fork_request(make_fork_request(&record.tenant, &record.lease_id)).await,
        LeaseResponse::Denied(LeaseError::InvalidSpec { reason }) if reason.contains("Vault session")
    ));
    Ok(())
}
