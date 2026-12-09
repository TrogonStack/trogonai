use trogon_sandbox_contract::PathPrefix;

use super::*;
use crate::request_decision::HeaderEdits;

struct Fixed(RequestDecision);

#[async_trait]
impl RequestFilter for Fixed {
    async fn decide(&self, _request: &RequestView<'_>) -> RequestDecision {
        self.0.clone()
    }
}

fn view<'a>(host: &'a Host, method: &'a HttpMethod, path: &'a str) -> RequestView<'a> {
    RequestView {
        host,
        port: 80,
        method,
        path,
        query: None,
        sni: None,
        headers: &[],
        body: None,
        scheme: RequestScheme::Https,
        forms: None,
    }
}

fn policy(request_rules: Vec<RequestRule>) -> NetworkPolicy {
    NetworkPolicy::UserDefined {
        rules: Vec::new(),
        allow_ranges: Vec::new(),
        deny_ranges: Vec::new(),
        denied_domains: Vec::new(),
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules,
    }
}

#[tokio::test]
async fn a_policy_without_request_rules_has_no_filter() -> Result<(), Box<dyn std::error::Error>> {
    assert!(PolicyRequestFilter::from_policy(&policy(Vec::new()), &Arc::default()).is_none());
    assert!(PolicyRequestFilter::from_policy(&NetworkPolicy::AllowAll, &Arc::default()).is_none());
    Ok(())
}

#[tokio::test]
async fn the_policy_filter_applies_its_rules() -> Result<(), Box<dyn std::error::Error>> {
    let filter = PolicyRequestFilter::from_policy(
        &policy(vec![RequestRule {
            action: RequestRuleAction::Deny,
            domains: Vec::new(),
            methods: vec![HttpMethod::new("DELETE")?],
            path_prefix: Some(PathPrefix::new("/admin")?),
            headers: Vec::new(),
        }]),
        &Arc::default(),
    )
    .ok_or("expected a value")?;
    let host = Host::new("api.example.com")?;
    let delete = HttpMethod::new("DELETE")?;
    let get = HttpMethod::new("GET")?;
    assert_eq!(
        filter.decide(&view(&host, &delete, "/admin/x")).await,
        RequestDecision::Deny
    );
    assert_eq!(
        filter.decide(&view(&host, &get, "/admin/x")).await,
        RequestDecision::Allow
    );
    assert_eq!(
        filter.decide(&view(&host, &delete, "/public")).await,
        RequestDecision::Allow
    );
    Ok(())
}

#[tokio::test]
async fn every_filter_must_allow() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host::new("a.test")?;
    let get = HttpMethod::new("GET")?;
    let both_allow = AllOf(vec![
        Arc::new(Fixed(RequestDecision::Allow)),
        Arc::new(Fixed(RequestDecision::Allow)),
    ]);
    let one_denies = AllOf(vec![
        Arc::new(Fixed(RequestDecision::Allow)),
        Arc::new(Fixed(RequestDecision::Deny)),
    ]);
    assert_eq!(both_allow.decide(&view(&host, &get, "/")).await, RequestDecision::Allow);
    assert_eq!(one_denies.decide(&view(&host, &get, "/")).await, RequestDecision::Deny);
    Ok(())
}

#[test]
fn schemes_and_verdicts_describe_themselves() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(RequestScheme::Http.as_str(), "http");
    assert_eq!(RequestScheme::Https.as_str(), "https");
    assert!(RequestDecision::from(true).is_allow());
    assert!(!RequestDecision::from(false).is_allow());
    assert!(RequestDecision::AllowWith(RequestAllow::new()).is_allow());
    Ok(())
}

#[tokio::test]
async fn all_of_asks_every_filter_in_turn() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host::new("a.test")?;
    let get = HttpMethod::new("GET")?;
    let both_allow = all_of(vec![
        Arc::new(Fixed(RequestDecision::Allow)),
        Arc::new(Fixed(RequestDecision::Allow)),
    ]);
    assert_eq!(both_allow.decide(&view(&host, &get, "/")).await, RequestDecision::Allow);
    let edits = RequestAllow::new().edits(HeaderEdits::new().remove("a")?);
    let editing = all_of(vec![Arc::new(Fixed(RequestDecision::AllowWith(edits.clone())))]);
    assert_eq!(
        editing.decide(&view(&host, &get, "/")).await,
        RequestDecision::AllowWith(edits)
    );
    Ok(())
}

#[tokio::test]
async fn assembled_checks_combine_the_policy_rules_and_the_custom_filter() -> Result<(), Box<dyn std::error::Error>> {
    let rules = policy(vec![RequestRule {
        action: RequestRuleAction::Deny,
        domains: Vec::new(),
        methods: vec![HttpMethod::new("DELETE")?],
        path_prefix: None,
        headers: Vec::new(),
    }]);
    let custom: Arc<dyn RequestFilter> = Arc::new(Fixed(RequestDecision::Allow));
    assert!(RequestChecks::assembled(&policy(Vec::new()), &Arc::default(), None, None, false, None, None).is_none());
    let alone = RequestChecks::assembled(
        &policy(Vec::new()),
        &Arc::default(),
        Some(&custom),
        None,
        false,
        None,
        None,
    );
    assert!(alone.is_some());
    let both = RequestChecks::assembled(&rules, &Arc::default(), Some(&custom), None, true, None, None)
        .ok_or("expected checks")?;
    assert!(both.plaintext_header_set());
    assert_eq!(format!("{both:?}"), "RequestChecks { .. }");
    Ok(())
}

#[test]
fn checks_carry_their_mutators_and_the_plaintext_switch() -> Result<(), Box<dyn std::error::Error>> {
    let mutator: Arc<dyn HeaderMutator> = Arc::new(|_: &mut Vec<(String, String)>, _: &Host| {});
    let checks = RequestChecks::new(Arc::new(Fixed(RequestDecision::Allow)));
    assert!(!checks.plaintext_header_set());
    assert!(checks.mutator().is_none());
    assert!(checks.plaintext_mutator().is_none());
    let checks = checks
        .with_plaintext_header_set(true)
        .with_header_mutator(Arc::clone(&mutator))
        .with_plaintext_header_mutator(mutator);
    assert!(checks.plaintext_header_set());
    assert!(checks.mutator().is_some());
    assert!(checks.plaintext_mutator().is_some());
    Ok(())
}

fn capped(maximum: u32, path: &str) -> Result<RequestRule, Box<dyn std::error::Error>> {
    Ok(RequestRule {
        action: RequestRuleAction::AllowUpTo(trogon_sandbox_contract::CallLimit::new(maximum, 3600)?),
        domains: Vec::new(),
        methods: vec![HttpMethod::new("POST")?],
        path_prefix: Some(PathPrefix::new(path)?),
        headers: Vec::new(),
    })
}

#[tokio::test]
async fn a_capped_rule_refuses_the_request_past_its_limit_with_its_own_reason() -> Result<(), Box<dyn std::error::Error>>
{
    let filter = PolicyRequestFilter::from_policy(&policy(vec![capped(2, "/upload")?]), &Arc::default())
        .ok_or("expected a filter")?;
    let host = Host::new("api.example.com")?;
    let post = HttpMethod::new("POST")?;
    let get = HttpMethod::new("GET")?;
    for _ in 0..2 {
        assert!(matches!(
            filter.decide(&view(&host, &post, "/upload")).await,
            RequestDecision::Allow
        ));
    }
    assert!(
        matches!(
            filter.decide(&view(&host, &get, "/upload")).await,
            RequestDecision::Allow
        ),
        "a request the rule does not match is not counted"
    );
    let RequestDecision::DenyWith(denial) = filter.decide(&view(&host, &post, "/upload")).await else {
        return Err("the third request should be refused".into());
    };
    assert_eq!(denial.answer_status(), 429);
    assert_eq!(
        denial.violation_reason(),
        trogon_sandbox_contract::EgressViolationReason::CallLimitReached
    );
    assert!(
        denial.denial_reason().contains("2 requests in 3600 seconds"),
        "{}",
        denial.denial_reason()
    );
    Ok(())
}

#[tokio::test]
async fn a_replaced_policy_keeps_the_count_of_a_rule_it_keeps() -> Result<(), Box<dyn std::error::Error>> {
    let counters = Arc::default();
    let host = Host::new("api.example.com")?;
    let post = HttpMethod::new("POST")?;
    let before =
        PolicyRequestFilter::from_policy(&policy(vec![capped(1, "/upload")?]), &counters).ok_or("expected a filter")?;
    assert!(matches!(
        before.decide(&view(&host, &post, "/upload")).await,
        RequestDecision::Allow
    ));

    let deny_admin = RequestRule {
        action: RequestRuleAction::Deny,
        domains: Vec::new(),
        methods: Vec::new(),
        path_prefix: Some(PathPrefix::new("/admin")?),
        headers: Vec::new(),
    };
    let reordered = PolicyRequestFilter::from_policy(&policy(vec![deny_admin, capped(1, "/upload")?]), &counters)
        .ok_or("expected a filter")?;
    assert!(matches!(
        reordered.decide(&view(&host, &post, "/upload")).await,
        RequestDecision::DenyWith(_)
    ));

    let raised =
        PolicyRequestFilter::from_policy(&policy(vec![capped(2, "/upload")?]), &counters).ok_or("expected a filter")?;
    assert!(
        matches!(
            raised.decide(&view(&host, &post, "/upload")).await,
            RequestDecision::Allow
        ),
        "a changed limit is a new rule with a new count"
    );
    Ok(())
}

/// Denies the first request it sees and allows the rest.
struct DeniesFirst(std::sync::atomic::AtomicBool);

#[async_trait]
impl RequestFilter for DeniesFirst {
    async fn decide(&self, _request: &RequestView<'_>) -> RequestDecision {
        RequestDecision::from(self.0.swap(true, std::sync::atomic::Ordering::SeqCst))
    }
}

#[tokio::test]
async fn a_capped_request_the_custom_filter_refuses_leaves_the_window_unspent() -> Result<(), Box<dyn std::error::Error>>
{
    let host = Host::new("a.test")?;
    let post = HttpMethod::new("POST")?;
    let custom: Arc<dyn RequestFilter> = Arc::new(DeniesFirst(Default::default()));
    let checks = RequestChecks::assembled(
        &policy(vec![capped(1, "/limited")?]),
        &Arc::default(),
        Some(&custom),
        None,
        false,
        None,
        None,
    )
    .ok_or("expected checks")?;
    let (refused, slot) = checks.decide(&view(&host, &post, "/limited")).await;
    assert_eq!(refused, RequestDecision::Deny);
    assert!(slot.is_none());
    let (allowed, slot) = checks.decide(&view(&host, &post, "/limited")).await;
    assert_eq!(allowed, RequestDecision::Allow, "the refused request was not counted");
    slot.ok_or("expected the rule's place")?.commit();
    let (spent, _) = checks.decide(&view(&host, &post, "/limited")).await;
    assert!(matches!(spent, RequestDecision::DenyWith(_)));
    Ok(())
}

#[tokio::test]
async fn a_capped_place_dropped_before_the_request_goes_out_is_given_back() -> Result<(), Box<dyn std::error::Error>> {
    let host = Host::new("a.test")?;
    let post = HttpMethod::new("POST")?;
    let checks = RequestChecks::assembled(
        &policy(vec![capped(1, "/limited")?]),
        &Arc::default(),
        None,
        None,
        false,
        None,
        None,
    )
    .ok_or("expected checks")?;
    let (allowed, slot) = checks.decide(&view(&host, &post, "/limited")).await;
    assert_eq!(allowed, RequestDecision::Allow);
    drop(slot);
    let (again, slot) = checks.decide(&view(&host, &post, "/limited")).await;
    assert_eq!(again, RequestDecision::Allow);
    assert!(slot.is_some());
    Ok(())
}
