//! Requests read off a terminated connection and checked against its filters.

use std::sync::Arc;

use tokio::io::duplex;
use trogon_sandbox_contract::{HttpMethod, RefusedRequest};

use super::tests::{get, guard};
use super::*;

struct CountingObserver(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl crate::request_filter::DeniedRequestObserver for CountingObserver {
    async fn request_denied(
        &self,
        _host: &str,
        _port: u16,
        _request: RefusedRequest,
        _reason: trogon_sandbox_contract::EgressViolationReason,
    ) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn checked_guard(
    rule: trogon_sandbox_contract::RequestRule,
) -> Result<(RequestGuard, Arc<CountingObserver>), Box<dyn std::error::Error>> {
    let policy = trogon_sandbox_contract::NetworkPolicy::UserDefined {
        rules: Vec::new(),
        allow_ranges: Vec::new(),
        deny_ranges: Vec::new(),
        denied_domains: Vec::new(),
        opaque_tunnels: trogon_sandbox_contract::OpaqueTunnelPolicy::Allow,
        request_rules: vec![rule],
    };
    let observer = Arc::new(CountingObserver(Default::default()));
    let filter =
        crate::request_filter::PolicyRequestFilter::from_policy(&policy, &Arc::default()).ok_or("expected a value")?;
    let checks = RequestChecks::new(Arc::new(filter)).with_observer(observer.clone());
    Ok((guard().with_request_checks(Some(checks)), observer))
}

fn deny_rule(
    methods: &[&str],
    prefix: Option<&str>,
) -> Result<trogon_sandbox_contract::RequestRule, Box<dyn std::error::Error>> {
    Ok(trogon_sandbox_contract::RequestRule {
        action: trogon_sandbox_contract::RequestRuleAction::Deny,
        domains: Vec::new(),
        methods: methods
            .iter()
            .map(|method| HttpMethod::new(*method))
            .collect::<Result<_, _>>()?,
        path_prefix: prefix.map(trogon_sandbox_contract::PathPrefix::new).transpose()?,
        headers: Vec::new(),
    })
}

pub(super) async fn checked(guard: &RequestGuard, bytes: &[u8]) -> Result<(bool, String), Box<dyn std::error::Error>> {
    let (mut client, mut server) = duplex(64 * 1024);
    client.write_all(bytes).await?;
    let mut buf = Vec::new();
    let parsed = read_checked_request(&mut server, &mut buf, guard).await?;
    drop(server);
    let mut answer = String::new();
    client.read_to_string(&mut answer).await?;
    Ok((parsed.is_some(), answer))
}

#[tokio::test]
async fn terminated_requests_are_checked_against_the_request_rules() -> Result<(), Box<dyn std::error::Error>> {
    let (guard, observer) = checked_guard(deny_rule(&["DELETE"], Some("/admin"))?)?;
    let (allowed, _) = checked(&guard, &get("/admin/x")).await?;
    assert!(allowed);
    let (allowed, _) = checked(&guard, b"DELETE /public HTTP/1.1\r\nHost: api.example.com\r\n\r\n").await?;
    assert!(allowed);
    assert_eq!(observer.0.load(std::sync::atomic::Ordering::SeqCst), 0);

    let (allowed, answer) = checked(&guard, b"DELETE /admin/x?y=1 HTTP/1.1\r\nHost: api.example.com\r\n\r\n").await?;
    assert!(!allowed);
    assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
    assert!(answer.contains("denied by sandbox policy\n"), "{answer}");
    assert_eq!(observer.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}
