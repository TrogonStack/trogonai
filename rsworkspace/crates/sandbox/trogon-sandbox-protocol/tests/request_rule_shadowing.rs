//! The contract's shadowing check agrees with the matcher the proxy runs: when
//! it says an earlier request rule covers a later one, every request the later
//! rule matches is matched by the earlier one too.

use trogon_sandbox_contract::{
    DomainPattern, HeaderCondition, HeaderName, HeaderValue, Host, HttpMethod, NetworkPolicy, OpaqueTunnelPolicy,
    PathPrefix, RequestRule, RequestRuleAction, ShadowedRule,
};
use trogon_sandbox_protocol::{RequestSummary, request_rule_matches};

type TestResult = Result<(), Box<dyn std::error::Error>>;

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

fn rules() -> Result<Vec<RequestRule>, Box<dyn std::error::Error>> {
    let domains: [&[&str]; 4] = [
        &[],
        &["api.example.com"],
        &["*.example.com"],
        &["other.test", "api.example.com"],
    ];
    let methods: [&[&str]; 3] = [&[], &["GET"], &["GET", "POST"]];
    let paths = [None, Some("/"), Some("/api"), Some("/api/v1"), Some("/apiary")];
    let headers: [&[(&str, Option<&str>)]; 4] = [
        &[],
        &[("x-team", None)],
        &[("x-team", Some("a"))],
        &[("x-team", Some("b")), ("x-other", None)],
    ];
    let mut rules = Vec::new();
    for domain in domains {
        for method in methods {
            for path in paths {
                for header in headers {
                    rules.push(request_rule(domain, method, path, header)?);
                }
            }
        }
    }
    Ok(rules)
}

fn shadows(earlier: &RequestRule, later: &RequestRule) -> bool {
    let policy = NetworkPolicy::UserDefined {
        rules: vec![],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: OpaqueTunnelPolicy::Refuse,
        request_rules: vec![earlier.clone(), later.clone()],
    };
    matches!(
        policy.first_shadowed_rule(),
        Some(ShadowedRule::RequestRule { covered: 1, by: 0 })
    )
}

#[test]
fn a_shadowed_request_rule_matches_nothing_its_earlier_rule_does_not() -> TestResult {
    let hosts = ["api.example.com", "www.example.com", "example.com", "other.test"]
        .map(Host::new)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let methods = ["GET", "POST", "DELETE"]
        .map(HttpMethod::new)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let paths = ["/", "/api", "/api/v1/x", "/apiary", "/API", "/api%2Fv1", "/api//v1"];
    let header_sets: [Vec<(String, String)>; 4] = [
        vec![],
        vec![("X-Team".into(), "a".into())],
        vec![("x-team".into(), " b ".into()), ("x-other".into(), "1".into())],
        vec![("x-team".into(), "a".into()), ("x-other".into(), "".into())],
    ];
    let rules = rules()?;
    let mut shadowed_pairs = 0;
    for earlier in &rules {
        for later in &rules {
            if !shadows(earlier, later) {
                continue;
            }
            shadowed_pairs += 1;
            for host in &hosts {
                for method in &methods {
                    for path in paths {
                        for headers in &header_sets {
                            let request = RequestSummary {
                                host,
                                port: 443,
                                method,
                                path,
                                headers,
                            };
                            assert!(
                                !request_rule_matches(later, &request) || request_rule_matches(earlier, &request),
                                "{later:?} is said to be shadowed by {earlier:?}, but {method} {host}{path} {headers:?} reaches it"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(
        shadowed_pairs > 1000,
        "only {shadowed_pairs} shadowed pairs were checked"
    );
    Ok(())
}
