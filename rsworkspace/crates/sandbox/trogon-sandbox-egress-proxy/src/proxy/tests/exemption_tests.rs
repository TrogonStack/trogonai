//! Flows the operator exempts from TLS termination.

use super::*;

fn exempt_host(host: &str) -> Result<trogon_sandbox_contract::TlsInterceptionExemptions, Box<dyn std::error::Error>> {
    Ok(trogon_sandbox_contract::TlsInterceptionExemptions::new(
        [host.parse()?],
        [],
    ))
}

fn exempt_address(
    text: &str,
) -> Result<trogon_sandbox_contract::TlsInterceptionExemptions, Box<dyn std::error::Error>> {
    Ok(trogon_sandbox_contract::TlsInterceptionExemptions::new(
        [],
        [range(text)?],
    ))
}

#[tokio::test]
async fn without_an_exemption_terminate_all_terminates_an_allowed_host() -> TestResult {
    let (outcome, _) = transparent_connection_configured(
        rule_policy(&[])?,
        resolver_answering(&["127.0.0.1"])?,
        client_hello_with_sni("api.example.com"),
        NetworkOptions::default().terminating(),
    )
    .await?;
    assert!(is_terminated_not_relayed(&outcome), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn a_hostname_exemption_with_a_live_binding_relays_without_termination() -> TestResult {
    let (outcome, dialed) = transparent_connection_configured(
        rule_policy(&[])?,
        resolver_answering(&["127.0.0.1"])?,
        client_hello_with_sni("api.example.com"),
        NetworkOptions::default()
            .terminating()
            .exempting(exempt_host("api.example.com")?),
    )
    .await?;
    assert_relayed(&outcome, dialed);
    Ok(())
}

#[tokio::test]
async fn a_hostname_exemption_without_a_binding_does_not_apply() -> TestResult {
    // Admitted by address, so the allow itself demanded no name binding;
    // the exemption alone must not buy an uninspected tunnel.
    let (outcome, _) = transparent_connection_configured(
        rule_policy(&["127.0.0.1/32"])?,
        resolver_answering(&["203.0.113.9"])?,
        client_hello_with_sni("other.exempt.test"),
        NetworkOptions::default()
            .terminating()
            .exempting(exempt_host("other.exempt.test")?),
    )
    .await?;
    assert!(is_terminated_not_relayed(&outcome), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn an_exemption_grants_no_egress() -> TestResult {
    for policy in [NetworkPolicy::DenyAll, unlisted_policy()] {
        let (outcome, dialed) = transparent_connection_configured(
            policy,
            resolver_answering(&["127.0.0.1"])?,
            client_hello_with_sni("api.example.com"),
            NetworkOptions::default()
                .strict()
                .exempting(trogon_sandbox_contract::TlsInterceptionExemptions::new(
                    ["api.example.com".parse()?],
                    [range("127.0.0.0/8")?],
                )),
        )
        .await?;
        assert_eq!(denied_reason(outcome)?, EgressViolationReason::PolicyDenied);
        assert!(!dialed);
    }
    Ok(())
}

#[tokio::test]
async fn an_exemption_does_not_lift_the_address_floor() -> TestResult {
    let resolver = VettingResolver::new(Arc::new(StubLookup(vec!["127.0.0.1".parse()?])), SsrfFloor::system());
    let (outcome, dialed) = transparent_connection_configured(
        NetworkPolicy::AllowAll,
        resolver,
        client_hello_with_sni("api.example.com"),
        NetworkOptions::default().exempting(exempt_address("127.0.0.0/8")?),
    )
    .await?;
    assert_eq!(
        denied_reason(outcome)?,
        EgressViolationReason::DestinationAddressDenied(AddressDenialClass::Loopback)
    );
    assert!(!dialed);
    Ok(())
}

#[tokio::test]
async fn an_exemption_does_not_admit_a_name_the_proxy_cannot_bind() -> TestResult {
    let (outcome, dialed) = transparent_connection_configured(
        rule_policy(&[])?,
        resolver_answering(&["203.0.113.9"])?,
        client_hello_with_sni("api.example.com"),
        NetworkOptions::default().exempting(exempt_host("api.example.com")?),
    )
    .await?;
    assert_eq!(denied_reason(outcome)?, EgressViolationReason::SniDestinationMismatch);
    assert!(!dialed);
    Ok(())
}

#[tokio::test]
async fn an_exempt_flow_bypasses_credential_injection_and_inspection() -> TestResult {
    let policy = NetworkPolicy::UserDefined {
        rules: vec![trogon_sandbox_contract::DomainRule {
            domain: "api.example.com".parse()?,
            action: trogon_sandbox_contract::DomainRuleAction::Transform(test_credential_transform(vec![])?),
        }],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![],
    };
    let (terminated, _) = transparent_connection_configured(
        policy.clone(),
        resolver_answering(&["127.0.0.1"])?,
        client_hello_with_sni("api.example.com"),
        NetworkOptions::default(),
    )
    .await?;
    assert!(is_terminated_not_relayed(&terminated), "{terminated:?}");

    let (outcome, dialed) = transparent_connection_configured(
        policy,
        resolver_answering(&["127.0.0.1"])?,
        client_hello_with_sni("api.example.com"),
        NetworkOptions::default().exempting(exempt_host("api.example.com")?),
    )
    .await?;
    assert_relayed(&outcome, dialed);
    Ok(())
}

#[tokio::test]
async fn an_address_exemption_covers_a_flow_with_no_name() -> TestResult {
    let context = test_tls_intercept_context()?.with_network_options(Arc::new(
        NetworkOptions::default().exempting(exempt_address("203.0.113.0/24")?),
    ));
    let resolver = resolver_answering(&[])?;
    for (ip, expected) in [
        ("203.0.113.7", true),
        ("::ffff:203.0.113.7", true),
        ("198.51.100.7", false),
    ] {
        let covered = exempt_from_interception(&context, &resolver, None, ip.parse()?, 443).await;
        assert_eq!(covered, expected, "{ip}");
    }
    Ok(())
}

#[tokio::test]
async fn a_hostname_exemption_never_covers_a_flow_with_no_name() -> TestResult {
    let context = test_tls_intercept_context()?.with_network_options(Arc::new(
        NetworkOptions::default().exempting(exempt_host("*.example.com")?),
    ));
    let resolver = resolver_answering(&["203.0.113.7"])?;
    let edge: IpAddr = "203.0.113.7".parse()?;
    for (sni, expected) in [
        (None, false),
        (Some("api.example.com"), true),
        (Some("api.example.net"), false),
    ] {
        let covered = exempt_from_interception(&context, &resolver, sni, edge, 443).await;
        assert_eq!(covered, expected, "{sni:?}");
    }
    Ok(())
}
