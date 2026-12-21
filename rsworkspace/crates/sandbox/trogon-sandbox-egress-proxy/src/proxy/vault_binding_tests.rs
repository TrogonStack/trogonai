use super::*;
use trogon_sandbox_contract::DomainRuleAction;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A substitution that starts with an empty registry, as the daemon's does when only a vault binding will fill it,
/// and the runtime bindings that add to it.
fn runtime_bound(inject: &str) -> Result<(SecretSubstitution, crate::RuntimeBindings), Box<dyn std::error::Error>> {
    use trogon_sandbox_contract::InjectHosts;
    let substitution = SecretSubstitution::new(std::sync::Arc::new(trogon_sandbox_protocol::SentinelRegistry::new()));
    let hosts = InjectHosts::new(vec![trogon_sandbox_contract::DomainPattern::new(inject)?])?;
    let bindings = crate::RuntimeBindings::new(substitution.clone(), hosts);
    Ok((substitution, bindings))
}

#[test]
fn a_runtime_binding_terminates_its_inject_host_under_a_pass_through_rule_and_no_other() -> TestResult {
    let (substitution, bindings) = runtime_bound("api.example.com")?;
    let dispatch = |host: &'static str| {
        dispatch_with_secrets(
            dispatch_for_action(Some(host), Some(&DomainRuleAction::PassThrough)),
            Some(host),
            443,
            Some(&substitution),
        )
    };
    // Before a bind there is nothing to substitute, so nothing is terminated.
    assert_eq!(dispatch("api.example.com"), ConnectionDispatch::RawSplice);

    bindings.bind(
        "key-1",
        "API_TOKEN",
        "secret-ref",
        trogon_sandbox_protocol::RealValue::new("sk-live-0123456789abcdef".to_string()),
    )?;
    assert_eq!(
        dispatch("api.example.com"),
        ConnectionDispatch::TlsIntercept {
            sni_host: "api.example.com",
            domain_action: None,
        }
    );
    // An allowed host the binding does not inject at keeps being relayed, and so keeps the sentinel.
    assert_eq!(dispatch("other.example.net"), ConnectionDispatch::RawSplice);
    Ok(())
}
