use trogon_sandbox_contract::{
    AllowRange, DeniedDomain, DomainPattern, DomainRule, DomainRuleAction, HeaderCondition, HeaderName, HeaderValue,
    HttpMethod, IpRange, NetworkPolicy, OpaqueTunnelPolicy, PathPrefix, RequestRule, RequestRuleAction, ShadowedRule,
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

fn ranged(rules: &[&str], allow: &[&str], deny: &[&str]) -> Result<NetworkPolicy, Box<dyn std::error::Error>> {
    let mut ranged = policy(rules, &[])?;
    if let NetworkPolicy::UserDefined {
        allow_ranges,
        deny_ranges,
        ..
    } = &mut ranged
    {
        *allow_ranges = allow.iter().copied().map(AllowRange::new).collect::<Result<_, _>>()?;
        *deny_ranges = deny.iter().copied().map(IpRange::new).collect::<Result<_, _>>()?;
    }
    Ok(ranged)
}

#[test]
fn an_allow_range_inside_a_deny_range_never_allows() -> TestResult {
    let shadowed = ranged(&[], &["10.1.0.0/16", "192.168.0.0/16"], &["10.0.0.0/8"])?
        .first_shadowed_rule()
        .ok_or("expected a shadowed range")?;
    assert!(matches!(
        shadowed,
        ShadowedRule::AllowRangeDenied { range: 0, deny: 0, .. }
    ));
    assert_eq!(
        shadowed.to_string(),
        "allow_ranges[0] (\"10.1.0.0/16\") never allows anything: it lies inside deny_ranges[0] (\"10.0.0.0/8\")"
    );
    let single = ranged(&[], &["10.0.0.5:443"], &["10.0.0.0/24"])?.first_shadowed_rule();
    assert!(matches!(single, Some(ShadowedRule::AllowRangeDenied { .. })));
    Ok(())
}

#[test]
fn a_rule_for_an_address_a_deny_range_holds_never_applies() -> TestResult {
    let shadowed = ranged(&["10.0.0.7:443"], &[], &["10.0.0.0/8"])?.first_shadowed_rule();
    assert!(matches!(
        shadowed,
        Some(ShadowedRule::DeniedAddress { rule: 0, deny: 0, .. })
    ));
    let v6 = ranged(&["[2001:db8::1]"], &[], &["2001:db8::/32"])?.first_shadowed_rule();
    assert!(matches!(v6, Some(ShadowedRule::DeniedAddress { .. })));
    Ok(())
}

#[test]
fn ranges_only_partly_denied_or_of_another_family_still_decide() -> TestResult {
    let fine = ranged(
        &["10.0.0.7", "api.example.com"],
        &["10.0.0.0/8", "0.0.0.0/0", "2001:db8::/32", "::ffff:10.0.0.0/104"],
        &["10.128.0.0/9", "172.16.0.0/12"],
    )?;
    assert_eq!(fine.first_shadowed_rule(), None);
    Ok(())
}

#[test]
fn an_ip_range_knows_what_it_holds() -> TestResult {
    let range = IpRange::new("10.1.2.3/16")?;
    assert!(range.contains("10.1.255.255".parse()?));
    assert!(!range.contains("10.2.0.0".parse()?));
    assert!(!range.contains("::ffff:10.1.0.1".parse()?));
    assert!(IpRange::new("10.1.0.0/24")?.is_within(&range));
    assert!(range.is_within(&IpRange::new("0.0.0.0/0")?));
    assert!(!IpRange::new("10.0.0.0/8")?.is_within(&range));
    assert!(IpRange::new("2001:db8::1/128")?.is_within(&IpRange::new("2001:db8::/32")?));
    Ok(())
}

#[test]
fn a_mapped_deny_range_shadows_what_its_ipv4_range_holds() -> TestResult {
    let rule = ranged(&["203.0.113.7"], &[], &["::ffff:203.0.113.0/120"])?.first_shadowed_rule();
    assert!(matches!(rule, Some(ShadowedRule::DeniedAddress { .. })));
    let range = ranged(&[], &["203.0.113.0/25"], &["::ffff:203.0.113.0/120"])?.first_shadowed_rule();
    assert!(matches!(range, Some(ShadowedRule::AllowRangeDenied { .. })));
    Ok(())
}

fn request_rule(
    domains: &[&str],
    methods: &[&str],
    path: Option<&str>,
    headers: &[(&str, Option<&str>)],
) -> Result<RequestRule, Box<dyn std::error::Error>> {
    Ok(RequestRule {
        action: RequestRuleAction::Deny,
        domains: domains
            .iter()
            .copied()
            .map(DomainPattern::new)
            .collect::<Result<_, _>>()?,
        methods: methods.iter().copied().map(HttpMethod::new).collect::<Result<_, _>>()?,
        path_prefix: path.map(PathPrefix::new).transpose()?,
        headers: headers
            .iter()
            .map(|(name, value)| {
                Ok(HeaderCondition {
                    name: HeaderName::new(*name)?,
                    value: value.map(HeaderValue::new).transpose()?,
                })
            })
            .collect::<Result<_, Box<dyn std::error::Error>>>()?,
    })
}

fn with_request_rules(request_rules: Vec<RequestRule>) -> Result<NetworkPolicy, Box<dyn std::error::Error>> {
    Ok(NetworkPolicy::UserDefined {
        rules: vec![],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: OpaqueTunnelPolicy::Refuse,
        request_rules,
    })
}

#[test]
fn a_request_rule_an_earlier_one_covers_never_applies() -> TestResult {
    let shadowed = with_request_rules(vec![
        request_rule(&["*.example.com"], &[], Some("/api"), &[])?,
        request_rule(
            &["api.example.com"],
            &["post"],
            Some("/api/v1/"),
            &[("x-team", Some("a"))],
        )?,
    ])?
    .first_shadowed_rule()
    .ok_or("expected a shadowed request rule")?;
    assert_eq!(shadowed, ShadowedRule::RequestRule { covered: 1, by: 0 });
    assert_eq!(
        shadowed.to_string(),
        "request_rules[1] never applies: the earlier request_rules[0] matches every request it matches"
    );
    let catch_all = with_request_rules(vec![
        request_rule(&[], &[], None, &[])?,
        request_rule(&["api.example.com"], &[], None, &[])?,
    ])?
    .first_shadowed_rule();
    assert_eq!(catch_all, Some(ShadowedRule::RequestRule { covered: 1, by: 0 }));
    Ok(())
}

#[test]
fn a_narrower_earlier_request_rule_shadows_nothing() -> TestResult {
    let pairs = [
        // Narrower domains, methods, path, or an extra header on the earlier rule.
        (
            request_rule(&["api.example.com"], &[], None, &[])?,
            request_rule(&["*.example.com"], &[], None, &[])?,
        ),
        (
            request_rule(&["api.example.com"], &[], None, &[])?,
            request_rule(&[], &[], None, &[])?,
        ),
        (
            request_rule(&[], &["GET"], None, &[])?,
            request_rule(&[], &["GET", "POST"], None, &[])?,
        ),
        (
            request_rule(&[], &["GET"], None, &[])?,
            request_rule(&[], &[], None, &[])?,
        ),
        (
            request_rule(&[], &[], Some("/api/v1"), &[])?,
            request_rule(&[], &[], Some("/api"), &[])?,
        ),
        (
            request_rule(&[], &[], Some("/api"), &[])?,
            request_rule(&[], &[], Some("/apiary"), &[])?,
        ),
        (
            request_rule(&[], &[], Some("/api"), &[])?,
            request_rule(&[], &[], None, &[])?,
        ),
        (
            request_rule(&[], &[], None, &[("x-team", None)])?,
            request_rule(&[], &[], None, &[])?,
        ),
        (
            request_rule(&[], &[], None, &[("x-team", Some("a"))])?,
            request_rule(&[], &[], None, &[("x-team", Some("b"))])?,
        ),
    ];
    for (earlier, later) in pairs {
        let policy = with_request_rules(vec![earlier.clone(), later.clone()])?;
        assert_eq!(policy.first_shadowed_rule(), None, "{earlier:?} shadowed {later:?}");
    }
    Ok(())
}

#[test]
fn the_root_path_and_a_bare_header_cover_everything_of_theirs() -> TestResult {
    let shadowed = with_request_rules(vec![
        request_rule(&[], &[], Some("/"), &[("X-Team", None)])?,
        request_rule(&[], &["DELETE"], None, &[("x-team", Some("a")), ("x-other", None)])?,
    ])?
    .first_shadowed_rule();
    assert_eq!(shadowed, Some(ShadowedRule::RequestRule { covered: 1, by: 0 }));
    Ok(())
}
