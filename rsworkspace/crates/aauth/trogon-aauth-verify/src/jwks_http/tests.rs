use std::net::{IpAddr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

fn empty_jwks_body() -> String {
    serde_json::json!({ "keys": [] }).to_string()
}

/// Resolver tests hit a `wiremock` server on loopback, so they build the
/// client without the public-address DNS guard.
fn test_resolver() -> HttpJwksResolver {
    test_resolver_with_config(
        default_dwk_order(),
        RequestTimeout::default(),
        MaxResponseBytes::default(),
    )
}

fn test_resolver_with_config(
    dwk_order: Vec<WellKnownDwk>,
    timeout: RequestTimeout,
    max_response_bytes: MaxResponseBytes,
) -> HttpJwksResolver {
    HttpJwksResolver::without_dns_guard_for_test(dwk_order, timeout, max_response_bytes)
}

/// In-memory DNS answer used to exercise the guard without public DNS.
struct StaticDnsResolver {
    addrs: Vec<SocketAddr>,
}

impl StaticDnsResolver {
    fn new(addrs: impl IntoIterator<Item = SocketAddr>) -> Self {
        Self {
            addrs: addrs.into_iter().collect(),
        }
    }
}

impl Resolve for StaticDnsResolver {
    fn resolve(&self, _name: Name) -> Resolving {
        let addrs = self.addrs.clone();
        Box::pin(async move { Ok(Box::new(addrs.into_iter()) as Addrs) })
    }
}

#[test]
fn well_known_url_joins_base_and_dwk() {
    let dwk = WellKnownDwk::new(DWK_AGENT).unwrap();
    assert_eq!(
        well_known_url("https://issuer.example", &dwk),
        "https://issuer.example/.well-known/aauth-agent.json"
    );
}

#[test]
fn well_known_url_strips_trailing_slash_from_base() {
    let dwk = WellKnownDwk::new(DWK_AGENT).unwrap();
    let base = require_https_issuer("https://issuer.example/").unwrap();
    assert_eq!(
        well_known_url(base, &dwk),
        "https://issuer.example/.well-known/aauth-agent.json"
    );
}

#[test]
fn default_dwk_order_is_agent_resource_person() {
    let order = default_dwk_order();
    assert_eq!(
        order.iter().map(WellKnownDwk::as_str).collect::<Vec<_>>(),
        vec![DWK_AGENT, DWK_RESOURCE, DWK_PERSON]
    );
}

#[test]
fn well_known_dwk_rejects_empty() {
    assert!(matches!(WellKnownDwk::new(""), Err(WellKnownDwkError::Empty)));
    assert!(matches!(WellKnownDwk::new("   "), Err(WellKnownDwkError::Empty)));
}

#[test]
fn well_known_dwk_rejects_embedded_slash() {
    assert!(matches!(
        WellKnownDwk::new("a/b.json"),
        Err(WellKnownDwkError::ContainsSlash(_))
    ));
}

#[test]
fn require_https_issuer_accepts_https() {
    assert_eq!(
        require_https_issuer("https://issuer.example").unwrap(),
        "https://issuer.example"
    );
}

#[test]
fn require_https_issuer_rejects_http() {
    let err = require_https_issuer("http://issuer.example").unwrap_err();
    assert!(matches!(err, JwksError::Transport(_)));
}

#[test]
fn require_https_issuer_rejects_scheme_relative() {
    assert!(require_https_issuer("issuer.example").is_err());
}

#[test]
fn max_response_bytes_rejects_zero() {
    assert!(matches!(MaxResponseBytes::new(0), Err(MaxResponseBytesError::Zero)));
    assert!(MaxResponseBytes::new(1).is_ok());
}

#[test]
fn request_timeout_rejects_zero() {
    assert!(matches!(
        RequestTimeout::new(Duration::ZERO),
        Err(RequestTimeoutError::Zero)
    ));
    assert!(RequestTimeout::new(Duration::from_millis(1)).is_ok());
}

/// `resolve()` itself refuses non-https issuers before any network call, so
/// exercising it end-to-end against a live server would never reach the
/// network path for an `http://` wiremock URI. Assert the guard directly via
/// the public trait method instead.
#[tokio::test]
async fn resolve_rejects_http_issuer_without_network_call() {
    let resolver = HttpJwksResolver::new();
    let err = resolver.resolve("http://issuer.example").await.unwrap_err();
    assert!(matches!(err, JwksError::Transport(_)));
}

#[tokio::test]
async fn resolve_from_base_tries_dwks_in_order_until_one_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/aauth-agent.json"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/aauth-resource.json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(empty_jwks_body(), "application/json"))
        .mount(&server)
        .await;

    let resolver = test_resolver();
    let set = resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .expect("second dwk in order should resolve");
    assert!(set.keys.is_empty());
}

#[tokio::test]
async fn resolve_from_base_does_not_follow_redirects() {
    let server = MockServer::start().await;
    let target = format!("{}/internal/jwks.json", server.uri());
    Mock::given(method("GET"))
        .and(path("/.well-known/aauth-agent.json"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", target.as_str()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/internal/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(empty_jwks_body(), "application/json"))
        .expect(0)
        .mount(&server)
        .await;

    let resolver = test_resolver();
    let err = resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .expect_err("a redirect must not be followed");
    assert!(
        matches!(&err, JwksError::Transport(msg) if msg.contains("status 302")),
        "{err}"
    );
}

#[tokio::test]
async fn resolve_from_base_fails_when_all_dwks_miss() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let resolver = test_resolver();
    let err = resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .unwrap_err();
    match err {
        JwksError::Transport(msg) => {
            assert!(msg.contains("aauth-agent.json"));
            assert!(msg.contains("aauth-resource.json"));
            assert!(msg.contains("aauth-person.json"));
        }
        other => panic!("expected Transport error naming attempted dwks, got {other:?}"),
    }
}

#[tokio::test]
async fn resolve_from_base_reports_malformed_json_when_no_dwk_parses() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("not json", "application/json"))
        .mount(&server)
        .await;

    let resolver = test_resolver();
    let err = resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .unwrap_err();
    assert!(matches!(err, JwksError::Transport(msg) if msg.contains("malformed JWKS JSON")));
}

#[tokio::test]
async fn resolve_from_base_respects_custom_dwk_order() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/aauth-person.json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(empty_jwks_body(), "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/aauth-agent.json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(empty_jwks_body(), "application/json"))
        .mount(&server)
        .await;

    // Person is listed first, so it must win even though agent would also
    // succeed -- proves ordering, not just "first working dwk in default
    // order", drives the outcome.
    let resolver = test_resolver_with_config(
        vec![
            WellKnownDwk::new(DWK_PERSON).unwrap(),
            WellKnownDwk::new(DWK_AGENT).unwrap(),
        ],
        RequestTimeout::default(),
        MaxResponseBytes::default(),
    );
    let calls_person = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _ = &calls_person; // wiremock request log inspected via server.received_requests below.

    resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .expect("person dwk should resolve first");

    let requests = server.received_requests().await.expect("request log");
    assert_eq!(requests.len(), 1, "should stop after the first successful dwk");
    assert_eq!(requests[0].url.path(), "/.well-known/aauth-person.json");
}

#[tokio::test]
async fn resolve_from_base_enforces_response_size_cap_via_content_length() {
    let server = MockServer::start().await;
    let big_body = format!(r#"{{"keys": [], "padding": "{}"}}"#, "a".repeat(64));
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(big_body, "application/json"))
        .mount(&server)
        .await;

    let resolver = test_resolver_with_config(
        default_dwk_order(),
        RequestTimeout::default(),
        MaxResponseBytes::new(8).unwrap(),
    );
    let err = resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .unwrap_err();
    match err {
        JwksError::Transport(msg) => assert!(msg.contains("exceeds cap")),
        other => panic!("expected Transport error naming the size cap, got {other:?}"),
    }
}

#[tokio::test]
async fn resolve_rejects_ip_literal_issuers() {
    let resolver = HttpJwksResolver::new();
    for iss in ["https://127.0.0.1", "https://10.0.0.8:8443", "https://[::1]"] {
        let err = resolver.resolve(iss).await.expect_err("IP literal must be refused");
        assert!(matches!(err, JwksError::Transport(_)), "{iss}: {err}");
    }
}

#[tokio::test]
async fn resolve_rejects_localhost_issuers() {
    let resolver = HttpJwksResolver::new();
    for iss in ["https://localhost", "https://foo.localhost"] {
        let err = resolver.resolve(iss).await.expect_err("loopback must be refused");
        assert!(matches!(err, JwksError::Transport(_)), "{iss}: {err}");
    }
}

#[test]
fn require_https_issuer_rejects_loopback_names_with_a_trailing_dot() {
    for iss in ["https://localhost.", "https://foo.localhost.", "https://LOCALHOST."] {
        let err = require_https_issuer(iss).expect_err("loopback must be refused");
        assert!(
            matches!(&err, JwksError::Transport(msg) if msg.contains("loopback")),
            "{iss}: {err}"
        );
    }
}

#[tokio::test]
async fn resolve_rejects_issuers_outside_the_allowlist_before_any_fetch() {
    let resolver = HttpJwksResolver::new().with_allowed_issuers(["https://ap.example"]);
    let err = resolver
        .resolve("https://evil.example")
        .await
        .expect_err("unlisted issuer must be refused");
    assert!(matches!(err, JwksError::UnknownIssuer(_)));
}

#[test]
fn default_impl_delegates_to_new() {
    let resolver = HttpJwksResolver::default();
    assert_eq!(
        resolver.dwk_order.iter().map(WellKnownDwk::as_str).collect::<Vec<_>>(),
        vec![DWK_AGENT, DWK_RESOURCE, DWK_PERSON]
    );
}

#[tokio::test]
async fn resolve_from_base_aborts_streamed_body_over_cap_without_content_length() {
    // Set Transfer-Encoding: chunked explicitly so the response carries no
    // Content-Length header at all -- this exercises the streamed-read
    // abort path (the cap enforced per-chunk as bytes arrive), not the
    // upfront Content-Length check.
    let server = MockServer::start().await;
    let big_body = format!(r#"{{"keys": [], "padding": "{}"}}"#, "a".repeat(64));
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(big_body, "application/json")
                .append_header("Transfer-Encoding", "chunked"),
        )
        .mount(&server)
        .await;

    let resolver = test_resolver_with_config(
        default_dwk_order(),
        RequestTimeout::default(),
        MaxResponseBytes::new(8).unwrap(),
    );
    let err = resolver
        .resolve_from_base("https://issuer.example", &server.uri())
        .await
        .unwrap_err();
    match err {
        JwksError::Transport(msg) => assert!(msg.contains("response body exceeds cap")),
        other => panic!("expected Transport error naming the streamed body cap, got {other:?}"),
    }
}

#[test]
fn dns_guard_rejects_non_global_ipv4_addresses() {
    let rejected = [
        "0.0.0.0",
        "0.1.2.3",
        "10.0.0.1",
        "10.255.255.255",
        "100.64.0.1",
        "100.127.255.254",
        "127.0.0.1",
        "127.255.255.254",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "239.255.255.255",
        "240.0.0.1",
        "255.255.255.255",
    ];
    for raw in rejected {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(!is_globally_routable(ip), "{raw} must not be globally routable");
    }
}

#[test]
fn dns_guard_accepts_public_ipv4_addresses() {
    for raw in ["1.1.1.1", "8.8.8.8", "93.184.216.34", "151.101.1.69"] {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(is_globally_routable(ip), "{raw} must be globally routable");
    }
}

#[test]
fn dns_guard_rejects_non_global_ipv6_addresses() {
    let rejected = [
        "::",
        "::1",
        "::2",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "64:ff9b::7f00:1",
        "64:ff9b:1::1",
        "100::1",
        "2001::1",
        "2001:2::1",
        "2001:db8::1",
        "2002:7f00:1::",
        "3fff::1",
        "3fff:0fff::1",
        "5f00::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
    ];
    for raw in rejected {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(!is_globally_routable(ip), "{raw} must not be globally routable");
    }
}

#[test]
fn dns_guard_accepts_public_ipv6_addresses() {
    for raw in [
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
        "2a00:1450:4001::1",
    ] {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(is_globally_routable(ip), "{raw} must be globally routable");
    }
}

fn guarded(addrs: impl IntoIterator<Item = SocketAddr>) -> GuardedDnsResolver {
    GuardedDnsResolver {
        inner: Arc::new(StaticDnsResolver::new(addrs)),
        enforce: true,
    }
}

#[tokio::test]
async fn guarded_dns_resolver_allows_public_addresses() {
    let addrs: Vec<SocketAddr> = vec![
        "93.184.216.34:443".parse().unwrap(),
        "[2606:4700:4700::1111]:443".parse().unwrap(),
    ];
    let resolver = guarded(addrs.clone());
    let resolved: Vec<SocketAddr> = resolver
        .resolve("issuer.example".parse::<Name>().unwrap())
        .await
        .expect("public addresses must pass the guard")
        .collect();
    assert_eq!(resolved, addrs);
}

#[tokio::test]
async fn guarded_dns_resolver_refuses_loopback_answer() {
    let resolver = guarded([SocketAddr::from(([127, 0, 0, 1], 443))]);
    let err = resolver
        .resolve("issuer.example".parse::<Name>().unwrap())
        .await
        .err()
        .expect("loopback address must be refused");
    assert!(err.to_string().contains("127.0.0.1"), "{err}");
    assert!(err.to_string().contains("not globally routable"), "{err}");
}

#[tokio::test]
async fn guarded_dns_resolver_refuses_answer_containing_any_non_global_address() {
    let resolver = guarded([
        SocketAddr::from(([93, 184, 216, 34], 443)),
        SocketAddr::from(([10, 0, 0, 5], 443)),
    ]);
    let err = resolver
        .resolve("issuer.example".parse::<Name>().unwrap())
        .await
        .err()
        .expect("a mixed public/private answer must be refused");
    assert!(err.to_string().contains("10.0.0.5"), "{err}");
}

#[tokio::test]
async fn resolve_refuses_issuer_name_that_resolves_to_loopback() {
    // Injected DNS answer: `issuer.example` resolves to loopback without any
    // public DNS lookup, exercising the guard through the public `resolve`.
    let resolver = HttpJwksResolver::with_dns_resolver_for_test(
        vec![WellKnownDwk::new(DWK_AGENT).unwrap()],
        RequestTimeout::default(),
        MaxResponseBytes::default(),
        Arc::new(StaticDnsResolver::new([SocketAddr::from(([127, 0, 0, 1], 443))])),
    );
    let err = resolver
        .resolve("https://issuer.example")
        .await
        .expect_err("a name resolving to loopback must be refused");
    match err {
        JwksError::Transport(msg) => {
            assert!(msg.contains("127.0.0.1"), "{msg}");
            assert!(msg.contains("not globally routable"), "{msg}");
        }
        other => panic!("expected Transport error naming the DNS guard, got {other:?}"),
    }
}

#[tokio::test]
async fn allowed_issuers_can_use_a_pinned_internal_issuer() {
    // Pinning an issuer is an explicit trust decision, so the DNS guard is
    // disabled: a pinned name may legitimately resolve to loopback.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/.well-known/aauth-agent.json"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(empty_jwks_body(), "application/json"))
        .mount(&server)
        .await;
    let port = server.address().port();
    let base = format!("http://issuer.example:{port}");
    let dns_resolver: Arc<dyn Resolve> = Arc::new(StaticDnsResolver::new([SocketAddr::from(([127, 0, 0, 1], port))]));

    let guarded = HttpJwksResolver::with_dns_resolver_for_test(
        vec![WellKnownDwk::new(DWK_AGENT).unwrap()],
        RequestTimeout::default(),
        MaxResponseBytes::default(),
        dns_resolver.clone(),
    );
    let err = guarded
        .resolve_from_base("https://issuer.example", &base)
        .await
        .expect_err("the default guard must refuse a loopback answer");
    assert!(
        matches!(&err, JwksError::Transport(msg) if msg.contains("not globally routable")),
        "{err}"
    );

    let pinned = HttpJwksResolver::with_dns_resolver_for_test(
        vec![WellKnownDwk::new(DWK_AGENT).unwrap()],
        RequestTimeout::default(),
        MaxResponseBytes::default(),
        dns_resolver,
    )
    .with_allowed_issuers(["https://issuer.example"]);
    let set = pinned
        .resolve_from_base("https://issuer.example", &base)
        .await
        .expect("a pinned internal issuer must resolve");
    assert!(set.keys.is_empty());
}

#[test]
fn dns_guard_rfc9637_documentation_block_ends_at_its_slash_20() {
    assert!(!is_globally_routable("3fff:0100::1".parse().unwrap()));
    assert!(is_globally_routable("3fff:1000::1".parse().unwrap()));
}

#[tokio::test]
async fn resolve_ignores_environment_proxy_when_guarding() {
    // A proxy would resolve `issuer.example` itself, so the DNS guard would
    // never see the loopback answer. The guarded client must not use it.
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    // SAFETY: nextest runs each test in its own process, so no other thread
    // reads the environment while it is changed.
    unsafe {
        std::env::set_var("HTTPS_PROXY", &proxy_url);
        std::env::set_var("https_proxy", &proxy_url);
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");
    }
    let resolver = HttpJwksResolver::with_dns_resolver_for_test(
        vec![WellKnownDwk::new(DWK_AGENT).unwrap()],
        RequestTimeout::default(),
        MaxResponseBytes::default(),
        Arc::new(StaticDnsResolver::new([SocketAddr::from(([127, 0, 0, 1], 443))])),
    );
    let err = resolver
        .resolve("https://issuer.example")
        .await
        .expect_err("a name resolving to loopback must be refused");
    match err {
        JwksError::Transport(msg) => assert!(msg.contains("not globally routable"), "{msg}"),
        other => panic!("expected the DNS guard to refuse the fetch, got {other:?}"),
    }
}
