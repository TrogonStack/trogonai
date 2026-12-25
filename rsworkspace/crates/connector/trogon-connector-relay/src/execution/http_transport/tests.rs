#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::time::Duration;

use trogonai_proto::connections::catalog::v1alpha1::{
    ApiDestination, ProxyLimits, api_destination::Authentication as ApiDestinationAuthentication,
};
use trogonai_proto::connections::types::v1alpha1::{
    ApiDestinationId, ConnectionGrantId, ConnectionGrantRef, CredentialRoleName, HttpMethod, HttpRequestRestrictions,
    HttpRequestRule, HttpTransportProfile, ProjectResourceParent, ProxyBinding, ProxyBindingId,
};
use trogonai_proto::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;

use super::*;

const RELAY_ORIGIN: &str = "https://relay.example.invalid";
const UPSTREAM_HOST: &str = "api.example.invalid";

#[test]
fn generic_stream_requires_one_complete_responses_object_within_the_probe_limit() {
    let valid = "data: {\"type\":\"response.created\"}\n\n";
    for (prefix, expected) in [
        ("", true),
        (": keepalive\n\nid: 1\nevent: response.created\n", true),
        ("event: response.completed\n", false),
        ("data: [\"response.created\"]\n\n", false),
        ("data: unrelated\n\n", false),
        ("unrelated\n\n", false),
        ("data: {\"type\":\"response.created\"}\n", false),
    ] {
        let input = format!("{prefix}{valid}");
        let mut probe = native_responses::StreamProbe::default();
        for i in 1..=input.len() {
            assert_eq!(
                probe.recognizes(&input.as_bytes()[..i], i - 1),
                expected && i == input.len()
            );
        }
    }
    let long = format!(":{}\n\n{valid}", "x".repeat(64 * 1024));
    assert!(!native_responses::StreamProbe::default().recognizes(long.as_bytes(), 0));
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: ConnectionGrantId {
            value: "grant-1".to_owned(),
        }
        .into(),
        resource_parent: ProjectResourceParent {
            project_id: ProjectId {
                value: "project-1".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "access".to_owned(),
    }
}

fn binding(host: &str, port: u32, relay_origin: &str) -> AdmittedHttpBinding {
    AdmittedHttpBinding::new(
        ProxyBinding {
            binding_id: ProxyBindingId {
                value: "binding-1".to_owned(),
            }
            .into(),
            relay_origin: relay_origin.to_owned(),
            upstream: EgressHost {
                host: host.to_owned(),
                port,
            }
            .into(),
            credential_role: role().into(),
            api_destination_id: ApiDestinationId {
                value: "api".to_owned(),
            }
            .into(),
            transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        },
        grant_ref(),
        1,
    )
    .unwrap()
}

fn profile(host: &str, port: u32) -> ProxyProfile {
    ProxyProfile {
        api_destinations: vec![ApiDestination {
            id: ApiDestinationId {
                value: "api".to_owned(),
            }
            .into(),
            upstream: EgressHost {
                host: host.to_owned(),
                port,
            }
            .into(),
            default_for_authentication: true,
            authentication: Some(ApiDestinationAuthentication::CredentialRole(Box::new(role()))),
            file_import_rules: MessageField::none(),
        }],
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
        ..Default::default()
    }
}

fn signed_headers(body: &[u8], extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let digest = STANDARD.encode(Sha256::digest(body));
    let mut headers = vec![
        ("trogon-connection-context".to_owned(), "context".to_owned()),
        ("content-digest".to_owned(), format!("sha-256=:{digest}:")),
        ("signature".to_owned(), "connection=:c2ln:".to_owned()),
        ("signature-input".to_owned(), "connection=();created=1".to_owned()),
        ("accept-encoding".to_owned(), "identity".to_owned()),
        ("content-type".to_owned(), "application/json".to_owned()),
    ];
    headers.extend(
        extra
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    headers
}

fn request<'a>(
    method: &'a str,
    target: &'a str,
    headers: &'a [(String, String)],
    body: &'a [u8],
) -> HttpAdmissionRequest<'a> {
    HttpAdmissionRequest::new(method, target, headers, body)
}

fn fixture_transport() -> HttpTransport {
    let policy = EgressPolicy::loopback_fixture();
    assert!(!policy.require_https());
    assert!(policy.allow_non_public());
    let transport = HttpTransport::new(policy, TransportLimits::platform()).unwrap();
    assert!(transport.policy().allow_non_public());
    transport
}

fn reviewed_transport() -> HttpTransport {
    HttpTransport::new(EgressPolicy::reviewed(), TransportLimits::platform()).unwrap()
}

#[test]
fn fixture_egress_is_confined_to_loopback_addresses() {
    let policy = EgressPolicy::loopback_fixture();
    assert!(policy.permits_address("127.0.0.1".parse().unwrap()));
    assert!(policy.permits_address("::1".parse().unwrap()));
    assert!(!policy.permits_address("10.0.0.1".parse().unwrap()));
    assert!(!policy.permits_address("8.8.8.8".parse().unwrap()));
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn serve_raw(response: Vec<u8>) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut data = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            if let Some(header_end) = find_subslice(&data, b"\r\n\r\n") {
                let content_length = String::from_utf8_lossy(&data[..header_end])
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if data.len() >= header_end + 4 + content_length {
                    break;
                }
            }
        }
        stream.write_all(&response).unwrap();
        stream.flush().unwrap();
        data
    });
    (port, handle)
}

fn fixture_request<'a>(
    method: &'a str,
    path_query: &'a str,
    headers: &'a [(String, String)],
    body: &'a [u8],
) -> HttpAdmissionRequest<'a> {
    let target = format!("http://relay.fixture/v1/connection-proxy{path_query}");
    HttpAdmissionRequest::new(method, Box::leak(target.into_boxed_str()), headers, body)
}

#[test]
fn platform_limits_only_lower() {
    let mut profile = ProxyLimits {
        max_request_bytes: Some(1024),
        max_response_bytes: Some(u32::MAX),
        ..Default::default()
    };
    let limits = TransportLimits::platform().narrowed(Some(&profile)).unwrap();
    assert_eq!(limits.max_request_content, 1024);
    assert_eq!(limits.max_response_content, DEFAULT_MAX_RESPONSE_CONTENT);

    profile.max_in_flight_per_grant = Some(0);
    assert_eq!(
        TransportLimits::platform().narrowed(Some(&profile)).unwrap_err(),
        TransportError::InvalidLimits
    );
    profile.max_in_flight_per_grant = None;
    profile.max_request_header_bytes = Some(0);
    assert_eq!(
        TransportLimits::platform().narrowed(Some(&profile)).unwrap_err(),
        TransportError::InvalidLimits
    );
}

#[test]
fn only_model_streams_have_a_longer_default_and_release_limits_still_win() {
    let limits = TransportLimits::platform();
    assert_eq!(limits.total_deadline, Duration::from_secs(30));
    assert_eq!(limits.stream_deadline(), Duration::from_secs(60));
    for seconds in [12, 30] {
        let mut profile = ProxyLimits::default();
        profile.total_deadline.get_or_insert_default().seconds = seconds;
        let capped = limits.narrowed(Some(&profile)).unwrap();
        assert_eq!(capped.stream_deadline(), Duration::from_secs(seconds as u64));
        assert_eq!(capped.total_deadline, capped.stream_deadline());
    }
    for deadline in [Duration::ZERO, Duration::from_secs(61)] {
        let invalid = TransportLimits {
            model_stream_deadline: deadline,
            ..limits
        };
        assert_eq!(invalid.validated(), Err(TransportError::InvalidLimits));
        assert!(crate::execution::IngressLimits::new(invalid, 1).is_err());
    }
}

#[test]
fn public_address_policy_rejects_special_ranges() {
    assert!(TransportError::Connect.is_pre_dispatch());
    assert!(!TransportError::ResponseIncomplete.is_pre_dispatch());
    assert!(TransportError::CredentialEcho.is_response_rejection());
    assert!(!TransportError::ResponseIncomplete.is_response_rejection());
    for text in [
        "0.1.2.3",
        "10.0.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.0.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "ff00::1",
        "2001::1",
        "2001:db8::1",
        "2002::1",
        "3fff::1",
        "::ffff:127.0.0.1",
        "::ffff:192.168.0.1",
    ] {
        let address = text.parse().unwrap();
        assert!(!is_public_address(address), "{text} must not be public");
    }
    assert!(is_public_address("93.184.216.34".parse().unwrap()));
    assert!(is_public_address("2606:4700:4700::1111".parse().unwrap()));
}

#[test]
fn response_policy_is_checked_before_preparing_a_provider_request() {
    let transport = reviewed_transport();
    let binding = binding("api.linear.app", 443, RELAY_ORIGIN);
    let profile = profile("api.linear.app", 443);
    let headers = signed_headers(b"{}", &[]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/graphql");
    let request = request("POST", &target, &headers, b"{}");
    assert!(matches!(
        transport.prepare(&binding, &profile, &[], &request),
        Err(TransportError::ResponsePolicy(ResponsePolicyError::MissingPolicy))
    ));
}

#[test]
fn prepare_carries_the_exact_signed_request() {
    let transport = reviewed_transport();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    let body = br#"{"title":"hello"}"#;
    let headers = signed_headers(body, &[("x-end-to-end", "kept"), ("accept", "application/json")]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/v1/issues?limit=1");
    let request = request("POST", &target, &headers, body);

    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    assert_eq!(prepared.method(), "POST");
    assert_eq!(prepared.url().as_str(), "https://api.example.invalid/v1/issues?limit=1");
    assert_eq!(prepared.authority(), "api.example.invalid");
    assert_eq!(prepared.body(), body);
    let names: Vec<&str> = prepared.headers().iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, vec!["accept-encoding", "content-type", "x-end-to-end", "accept"]);
    assert!(!names.contains(&"trogon-connection-context"));
    assert!(!names.contains(&"content-digest"));
    assert!(!names.contains(&"signature"));
    assert!(!names.contains(&"signature-input"));
}

#[test]
fn prepare_preserves_percent_encoded_signed_query_data() {
    let transport = reviewed_transport();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    let headers = signed_headers(b"", &[]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/assets/file?sig=abc%2Fdef%3D");

    let prepared = transport
        .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
        .unwrap();

    assert_eq!(
        prepared.url().as_str(),
        "https://api.example.invalid/assets/file?sig=abc%2Fdef%3D"
    );
}

#[test]
fn prepare_rejects_caller_credentials_and_routing_headers() {
    let transport = reviewed_transport();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    for (name, value) in [
        ("authorization", "Bearer caller"),
        ("cookie", "session=caller"),
        ("proxy-authorization", "Basic caller"),
        ("host", "evil.example"),
        ("content-length", "3"),
        ("x-forwarded-for", "203.0.113.1"),
        ("forwarded", "for=203.0.113.1"),
        ("via", "1.1 proxy"),
        ("range", "bytes=0-1"),
        ("if-range", "etag"),
        ("expect", "100-continue"),
    ] {
        let headers = signed_headers(b"", &[(name, value)]);
        let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/");
        let error = transport
            .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
            .unwrap_err();
        assert_eq!(error, TransportError::ForbiddenHeader, "{name}");
    }

    let headers = signed_headers(b"", &[("content-encoding", "gzip")]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/");
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[], &request("POST", &target, &headers, b""))
            .unwrap_err(),
        TransportError::ContentCoding
    );

    let mut headers = signed_headers(b"", &[]);
    for header in &mut headers {
        if header.0 == "accept-encoding" {
            header.1 = "gzip".to_owned();
        }
    }
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[], &request("POST", &target, &headers, b""))
            .unwrap_err(),
        TransportError::ContentCoding
    );
}

#[test]
fn prepare_rejects_unsafe_targets() {
    let transport = reviewed_transport();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    for path in [
        "//evil.example/x",
        "/../secret",
        "/./secret",
        "/a//b",
        "/a\\b",
        "/%2e%2e/secret",
        "/%2f/secret",
        "/%5c/secret",
        "/bad%zz",
        "/space here",
    ] {
        let headers = signed_headers(b"", &[]);
        let target = format!("{RELAY_ORIGIN}/v1/connection-proxy{path}");
        assert_eq!(
            transport
                .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
                .unwrap_err(),
            TransportError::InvalidTarget,
            "{path}"
        );
    }
}

#[test]
fn prepare_enforces_body_header_and_target_bounds() {
    let limits = TransportLimits {
        max_request_content: 4,
        ..TransportLimits::platform()
    };
    let transport = HttpTransport::new(EgressPolicy::reviewed(), limits).unwrap();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);

    let headers = signed_headers(b"12345", &[]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/x");
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[], &request("POST", &target, &headers, b"12345"))
            .unwrap_err(),
        TransportError::RequestContentTooLarge
    );

    let limits = TransportLimits {
        max_request_header_section: 96,
        ..TransportLimits::platform()
    };
    let transport = HttpTransport::new(EgressPolicy::reviewed(), limits).unwrap();
    let headers = signed_headers(b"", &[("x-long", "0123456789012345678901234567890123456789")]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/x");
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
            .unwrap_err(),
        TransportError::RequestHeadersTooLarge
    );

    let limits = TransportLimits {
        max_request_target: 16,
        ..TransportLimits::platform()
    };
    let transport = HttpTransport::new(EgressPolicy::reviewed(), limits).unwrap();
    let headers = signed_headers(b"", &[]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/this-path-is-long");
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
            .unwrap_err(),
        TransportError::RequestTargetTooLarge
    );
}

#[test]
fn prepare_rejects_get_and_head_bodies() {
    let transport = reviewed_transport();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    for method in ["GET", "HEAD"] {
        let headers = signed_headers(b"x", &[]);
        let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/");
        assert_eq!(
            transport
                .prepare(&binding, &profile, &[], &request(method, &target, &headers, b"x"))
                .unwrap_err(),
            TransportError::RequestContentTooLarge
        );
    }
}

#[test]
fn workload_request_must_match_the_pinned_destinations_file_import_rules() {
    let transport = reviewed_transport();
    let session = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let rules = |path: &str| HttpRequestRestrictions {
        rules: vec![HttpRequestRule {
            host: session.binding().upstream.clone(),
            methods: vec![HttpMethod::Get.into()],
            path_prefix: path.to_owned(),
        }],
    };
    let workload = AdmittedHttpBinding::new_file_import(session.binding().clone(), grant_ref(), 1)
        .unwrap()
        .with_restrictions(vec![rules("/api")]);
    let mut release = profile(UPSTREAM_HOST, 443);
    let headers = signed_headers(b"", &[]);
    let prepare = |binding: &AdmittedHttpBinding, profile: &ProxyProfile, path: &str| {
        let target = format!("{RELAY_ORIGIN}/v1/connection-proxy{path}");
        transport.prepare(
            binding,
            profile,
            binding.restrictions(),
            &request("GET", &target, &headers, b""),
        )
    };
    assert!(prepare(&session, &release, "/api/files.info").is_ok());
    assert_eq!(
        prepare(&workload, &release, "/api/files.info").unwrap_err(),
        TransportError::RestrictionDenied
    );
    release.api_destinations[0].file_import_rules = rules("/api/files.info").into();
    assert!(prepare(&workload, &release, "/api/files.info").is_ok());
    assert_eq!(
        prepare(&workload, &release, "/api/other").unwrap_err(),
        TransportError::RestrictionDenied
    );
    release.api_destinations[0].file_import_rules = rules("/other").into();
    assert_eq!(
        prepare(&workload, &release, "/other").unwrap_err(),
        TransportError::RestrictionDenied
    );
}

#[test]
fn restrictions_intersect_and_match_segment_boundaries() {
    let transport = reviewed_transport();
    let binding = binding(UPSTREAM_HOST, 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    let rule = |method: HttpMethod, prefix: &str| HttpRequestRule {
        host: EgressHost {
            host: UPSTREAM_HOST.to_owned(),
            port: 443,
        }
        .into(),
        methods: vec![method.into()],
        path_prefix: prefix.to_owned(),
    };
    let get_issues = HttpRequestRestrictions {
        rules: vec![rule(HttpMethod::HTTP_METHOD_GET, "/issues")],
    };

    for path in ["/issues", "/issues/123"] {
        let headers = signed_headers(b"", &[]);
        let target = format!("{RELAY_ORIGIN}/v1/connection-proxy{path}");
        let prepared = transport
            .prepare(
                &binding,
                &profile,
                std::slice::from_ref(&get_issues),
                &request("GET", &target, &headers, b""),
            )
            .unwrap();
        assert_eq!(prepared.url().path(), path);
    }

    for (method, path) in [("POST", "/issues"), ("GET", "/issues-old")] {
        let headers = signed_headers(b"", &[]);
        let target = format!("{RELAY_ORIGIN}/v1/connection-proxy{path}");
        assert_eq!(
            transport
                .prepare(
                    &binding,
                    &profile,
                    std::slice::from_ref(&get_issues),
                    &request(method, &target, &headers, b""),
                )
                .unwrap_err(),
            TransportError::RestrictionDenied
        );
    }

    let empty = HttpRequestRestrictions::default();
    let headers = signed_headers(b"", &[]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/issues");
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[empty], &request("GET", &target, &headers, b""))
            .unwrap_err(),
        TransportError::InvalidRestrictions
    );

    let post_only = HttpRequestRestrictions {
        rules: vec![rule(HttpMethod::HTTP_METHOD_POST, "/")],
    };
    assert_eq!(
        transport
            .prepare(
                &binding,
                &profile,
                &[get_issues, post_only],
                &request("GET", &target, &headers, b""),
            )
            .unwrap_err(),
        TransportError::RestrictionDenied
    );
}

#[test]
fn destination_must_match_the_release_profile() {
    let transport = reviewed_transport();
    let binding = binding("other.example", 443, RELAY_ORIGIN);
    let profile = profile(UPSTREAM_HOST, 443);
    let headers = signed_headers(b"", &[]);
    let target = format!("{RELAY_ORIGIN}/v1/connection-proxy/");
    assert_eq!(
        transport
            .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
            .unwrap_err(),
        TransportError::DestinationNotAdmitted
    );
}

#[test]
fn relay_origin_must_be_a_bare_origin() {
    let transport = reviewed_transport();
    let profile = profile(UPSTREAM_HOST, 443);
    for origin in [
        "https://relay.example.invalid/",
        "https://relay.example.invalid/path",
        "https://user@relay.example.invalid",
        "http://relay.example.invalid",
    ] {
        let binding = binding(UPSTREAM_HOST, 443, origin);
        let headers = signed_headers(b"", &[]);
        let target = format!("{origin}/v1/connection-proxy/");
        assert_eq!(
            transport
                .prepare(&binding, &profile, &[], &request("GET", &target, &headers, b""))
                .unwrap_err(),
            TransportError::InvalidBinding,
            "{origin}"
        );
    }
}

#[tokio::test]
async fn response_policy_strips_sensitive_headers() {
    let (port, server) = serve_raw(
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: session=x\r\nTrogon-Connection-Evil: y\r\nX-Keep: yes\r\n\r\nok"
            .to_vec(),
    );
    let transport = fixture_transport();
    let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
    let profile = profile("127.0.0.1", u32::from(port));
    let headers = signed_headers(b"", &[]);
    let request = fixture_request("GET", "/resource", &headers, b"");
    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    let response = transport.send(&prepared, &[], Duration::from_secs(2)).await.unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), b"ok");
    assert!(response.headers().iter().any(|(name, _)| name == "x-keep"));
    assert!(response.header("set-cookie").is_none());
    assert!(response.header("trogon-connection-evil").is_none());
    assert_eq!(response.header("x-keep"), Some(b"yes".as_slice()));
    assert_eq!(
        response.header("trogon-connection-response"),
        Some(b"upstream".as_slice())
    );
    let _ = server.join();
}

#[tokio::test]
async fn redirects_are_returned_without_being_followed() {
    let (port, server) = serve_raw(
        b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/elsewhere\r\nContent-Length: 0\r\n\r\n".to_vec(),
    );
    let transport = fixture_transport();
    let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
    let profile = profile("127.0.0.1", u32::from(port));
    let headers = signed_headers(b"", &[]);
    let request = fixture_request("GET", "/resource", &headers, b"");
    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    let response = transport.send(&prepared, &[], Duration::from_secs(2)).await.unwrap();

    assert_eq!(response.status(), 302);
    assert_eq!(
        response.header("location"),
        Some(b"http://127.0.0.1:9/elsewhere".as_slice())
    );
    let _ = server.join();
}

#[tokio::test]
async fn credential_bearing_locations_are_removed() {
    let (port, server) = serve_raw(
        b"HTTP/1.1 302 Found\r\nLocation: http://user:pass@127.0.0.1/elsewhere\r\nContent-Length: 0\r\n\r\n".to_vec(),
    );
    let transport = fixture_transport();
    let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
    let profile = profile("127.0.0.1", u32::from(port));
    let headers = signed_headers(b"", &[]);
    let request = fixture_request("GET", "/resource", &headers, b"");
    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    let response = transport.send(&prepared, &[], Duration::from_secs(2)).await.unwrap();

    assert!(response.header("location").is_none());
    let _ = server.join();
}

#[tokio::test]
async fn credential_echoes_are_rejected() {
    let (port, server) =
        serve_raw(b"HTTP/1.1 200 OK\r\nContent-Length: 19\r\nX-Provider: ok\r\n\r\nprefix secret-token".to_vec());
    let transport = fixture_transport();
    let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
    let profile = profile("127.0.0.1", u32::from(port));
    let headers = signed_headers(b"", &[]);
    let request = fixture_request("GET", "/resource", &headers, b"");
    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    let error = transport
        .send(&prepared, &[b"secret-token"], Duration::from_secs(2))
        .await
        .unwrap_err();

    assert_eq!(error, TransportError::CredentialEcho);
    let _ = server.join();
}

#[tokio::test]
async fn credential_echoes_in_headers_are_rejected() {
    let (port, server) = serve_raw(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX-Echo: secret-token\r\n\r\n".to_vec());
    let transport = fixture_transport();
    let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
    let profile = profile("127.0.0.1", u32::from(port));
    let headers = signed_headers(b"", &[]);
    let request = fixture_request("GET", "/resource", &headers, b"");
    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    let error = transport
        .send(&prepared, &[b"secret-token"], Duration::from_secs(2))
        .await
        .unwrap_err();

    assert_eq!(error, TransportError::CredentialEcho);
    let _ = server.join();
}

#[tokio::test]
async fn unsupported_response_codings_and_streams_are_rejected() {
    for (response, expected) in [
        (
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 0\r\n\r\n".to_vec(),
            TransportError::ResponseCoding,
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 0\r\n\r\n".to_vec(),
            TransportError::ResponseUnsupported,
        ),
        (
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 0\r\n\r\n".to_vec(),
            TransportError::ResponseUnsupported,
        ),
        (
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_vec(),
            TransportError::ResponseFraming,
        ),
    ] {
        let (port, server) = serve_raw(response);
        let transport = fixture_transport();
        let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
        let profile = profile("127.0.0.1", u32::from(port));
        let headers = signed_headers(b"", &[]);
        let request = fixture_request("GET", "/resource", &headers, b"");
        let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();
        let error = transport
            .send(&prepared, &[], Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(error, expected);
        let _ = server.join();
    }
}

#[tokio::test]
async fn oversized_response_bodies_are_aborted() {
    let (port, server) = serve_raw(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".to_vec());
    let limits = TransportLimits {
        max_response_content: 4,
        ..TransportLimits::platform()
    };
    let transport = HttpTransport::new(EgressPolicy::loopback_fixture(), limits).unwrap();
    let binding = binding("127.0.0.1", u32::from(port), "http://relay.fixture");
    let profile = profile("127.0.0.1", u32::from(port));
    let headers = signed_headers(b"", &[]);
    let request = fixture_request("GET", "/resource", &headers, b"");
    let prepared = transport.prepare(&binding, &profile, &[], &request).unwrap();

    let error = transport
        .send(&prepared, &[], Duration::from_secs(2))
        .await
        .unwrap_err();

    assert_eq!(error, TransportError::ResponseContentTooLarge);
    let _ = server.join();
}

#[test]
fn response_header_bounds_are_enforced() {
    let limits = TransportLimits {
        max_response_header_section: 32,
        ..TransportLimits::platform()
    };
    let transport = HttpTransport::new(EgressPolicy::reviewed(), limits).unwrap();
    let raw = vec![("x-long".to_owned(), vec![b'a'; 64])];
    assert_eq!(
        transport.check_response_header_bounds(&raw).unwrap_err(),
        TransportError::ResponseHeadersTooLarge
    );
}
use buffa::MessageField;
