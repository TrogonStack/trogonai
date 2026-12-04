//! A verdict the decider persists never leaves the policy with an entry that
//! decides nothing, which the broker would refuse when the policy is
//! published: the decider is only asked about destinations nothing listed.

use trogon_sandbox_contract::{DeniedDomain, DomainPattern, DomainRule, DomainRuleAction, Host, NetworkPolicy, Port};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn policy() -> Result<NetworkPolicy, Box<dyn std::error::Error>> {
    let rule = |domain: &str| -> Result<DomainRule, Box<dyn std::error::Error>> {
        Ok(DomainRule {
            domain: DomainPattern::new(domain)?,
            action: DomainRuleAction::PassThrough,
        })
    };
    Ok(NetworkPolicy::UserDefined {
        rules: vec![
            rule("api.example.com:443")?,
            rule("*.cdn.example.com")?,
            rule("10.0.0.7")?,
        ],
        allow_ranges: vec![],
        deny_ranges: vec![trogon_sandbox_contract::IpRange::new("192.168.0.0/16")?],
        denied_domains: vec![DeniedDomain::new("*.internal.example.com")?, DeniedDomain::new("*:22")?],
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Refuse,
        request_rules: vec![],
    })
}

#[test]
fn a_persisted_verdict_on_an_unlisted_destination_shadows_nothing() -> TestResult {
    let policy = policy()?;
    assert_eq!(policy.first_shadowed_rule(), None);
    let hosts = [
        "api.example.com",
        "example.com",
        "cdn.example.com",
        "a.cdn.example.com",
        "internal.example.com",
        "db.internal.example.com",
        "10.0.0.7",
        "10.0.0.8",
        "192.168.1.1",
    ];
    let mut asked = 0;
    for host in hosts {
        let host = Host::new(host)?;
        for port in [22, 443, 8443] {
            if !matches!(rule_host(&policy, &host, port), Ruling::Unlisted) {
                continue;
            }
            asked += 1;
            for decision in [Decision::Allow, Decision::Deny] {
                let amended = amended(&policy, &host, Port::new(port)?, decision).ok_or("the policy did not change")?;
                assert_eq!(
                    amended.first_shadowed_rule(),
                    None,
                    "{decision:?} for {host}:{port} left an entry that decides nothing"
                );
            }
        }
    }
    assert!(asked >= 6, "only {asked} destinations were unlisted");
    Ok(())
}
