use trogon_sandbox_contract::{
    DeniedDomain, DomainPattern, DomainRule, DomainRuleAction, NetworkPolicy, OpaqueTunnelPolicy, ShadowedRule,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn policy(rules: &[&str], denied: &[&str]) -> Result<NetworkPolicy, Box<dyn std::error::Error>> {
    Ok(NetworkPolicy::UserDefined {
        rules: rules
            .iter()
            .map(|domain| {
                Ok(DomainRule {
                    domain: DomainPattern::new(domain)?,
                    action: DomainRuleAction::PassThrough,
                })
            })
            .collect::<Result<_, Box<dyn std::error::Error>>>()?,
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: denied
            .iter()
            .copied()
            .map(DeniedDomain::new)
            .collect::<Result<_, _>>()?,
        opaque_tunnels: OpaqueTunnelPolicy::Refuse,
        request_rules: vec![],
    })
}

#[test]
fn a_rule_an_earlier_rule_covers_never_applies() -> TestResult {
    let shadowed = policy(&["*.example.com", "api.example.com:443"], &[])?
        .first_shadowed_rule()
        .ok_or("expected a shadowed rule")?;
    assert_eq!(
        shadowed,
        ShadowedRule::Rule {
            covered: 1,
            covered_domain: DomainPattern::new("api.example.com:443")?,
            by: 0,
            by_domain: DomainPattern::new("*.example.com")?,
        }
    );
    assert_eq!(
        shadowed.to_string(),
        "rules[1] (\"api.example.com:443\") never applies: the earlier rules[0] (\"*.example.com\") matches every destination it names"
    );
    Ok(())
}

#[test]
fn a_rule_a_later_broader_rule_covers_still_applies_first() -> TestResult {
    assert_eq!(
        policy(&["api.example.com", "*.example.com"], &[])?.first_shadowed_rule(),
        None
    );
    Ok(())
}

#[test]
fn the_same_rule_twice_shadows_the_second() -> TestResult {
    let shadowed = policy(&["github.com", "github.com"], &[])?.first_shadowed_rule();
    assert!(matches!(shadowed, Some(ShadowedRule::Rule { covered: 1, by: 0, .. })));
    Ok(())
}

#[test]
fn a_rule_a_denied_domain_covers_never_applies() -> TestResult {
    let shadowed = policy(&["api.example.com"], &["*.example.com"])?
        .first_shadowed_rule()
        .ok_or("expected a shadowed rule")?;
    assert!(matches!(shadowed, ShadowedRule::Denied { rule: 0, denied: 0, .. }));
    assert!(
        shadowed
            .to_string()
            .contains("denied_domains[0] (\"*.example.com\") refuses")
    );
    let everything = policy(&["github.com:22"], &["*:22"])?.first_shadowed_rule();
    assert!(matches!(everything, Some(ShadowedRule::Denied { .. })));
    Ok(())
}

#[test]
fn a_denied_domain_another_covers_decides_nothing() -> TestResult {
    let shadowed = policy(&[], &["admin.example.com", "*.example.com"])?.first_shadowed_rule();
    assert!(matches!(
        shadowed,
        Some(ShadowedRule::DeniedDomain { covered: 0, by: 1, .. })
    ));
    let twice = policy(&[], &["*:22", "*:22"])?.first_shadowed_rule();
    assert!(matches!(
        twice,
        Some(ShadowedRule::DeniedDomain { covered: 1, by: 0, .. })
    ));
    Ok(())
}

#[test]
fn partly_covered_entries_still_decide() -> TestResult {
    // A carve-out inside a broader allow, a rule on another port, and an apex next to its subdomains all decide.
    let fine = policy(
        &[
            "*.example.com",
            "example.com",
            "api.other.com:443",
            "api.other.com:8443",
        ],
        &["admin.example.com", "*.example.org:22"],
    )?;
    assert_eq!(fine.first_shadowed_rule(), None);
    assert_eq!(NetworkPolicy::AllowAll.first_shadowed_rule(), None);
    Ok(())
}
