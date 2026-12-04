use std::io::Write as _;
use std::sync::Mutex;

use flate2::Compression as FlateLevel;
use flate2::write::{GzEncoder, ZlibEncoder};
use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::url_policy::normalize;

const ZSTD_HELLO: &[u8] = b"\x28\xb5\x2f\xfd\x04\x58\x29\x00\x00\x68\x65\x6c\x6c\x6f\xa3\x6d\x9f\x88";

struct FixedAddresses(Vec<IpAddr>);

#[async_trait]
impl AddressResolver for FixedAddresses {
    async fn resolve(
        &self,
        _host: &str,
        _port: u16,
        _options: &FetchOptions,
    ) -> Result<Vec<IpAddr>, TransportFailureError> {
        Ok(self.0.clone())
    }
}

struct NoAddresses;

#[async_trait]
impl AddressResolver for NoAddresses {
    async fn resolve(
        &self,
        _host: &str,
        _port: u16,
        _options: &FetchOptions,
    ) -> Result<Vec<IpAddr>, TransportFailureError> {
        Ok(Vec::new())
    }
}

struct RefusingResolver;

#[async_trait]
impl AddressResolver for RefusingResolver {
    async fn resolve(
        &self,
        _host: &str,
        _port: u16,
        _options: &FetchOptions,
    ) -> Result<Vec<IpAddr>, TransportFailureError> {
        Err(TransportFailureError::Network("no dns".into()))
    }
}

#[derive(Default)]
struct Seen {
    host_headers: Vec<String>,
    urls: Vec<String>,
    server_names: Vec<String>,
    addresses: Vec<Vec<IpAddr>>,
}

struct Scripted {
    responses: Mutex<Vec<ConnectorResponse>>,
    repeat_last: bool,
    seen: Mutex<Seen>,
}

impl Scripted {
    fn of(responses: Vec<ConnectorResponse>) -> Self {
        Self {
            responses: Mutex::new(responses),
            repeat_last: false,
            seen: Mutex::new(Seen::default()),
        }
    }

    fn repeating(response: ConnectorResponse) -> Self {
        Self {
            responses: Mutex::new(vec![response]),
            repeat_last: true,
            seen: Mutex::new(Seen::default()),
        }
    }
}

#[async_trait]
impl PinnedConnector for Scripted {
    async fn get(
        &self,
        target: &PinnedTarget<'_>,
        _options: &FetchOptions,
    ) -> Result<ConnectorResponse, TransportFailureError> {
        let mut seen = self.seen.lock().expect("test fixture poisoned");
        seen.host_headers.push(target.host_header.to_owned());
        seen.urls.push(target.url.retrieval_url().to_owned());
        seen.server_names.push(target.tls_server_name.to_owned());
        seen.addresses.push(target.admitted_addresses.to_vec());
        drop(seen);

        let mut responses = self.responses.lock().expect("test fixture poisoned");
        if self.repeat_last && responses.len() == 1 {
            return Ok(responses[0].clone());
        }
        if responses.is_empty() {
            return Err(TransportFailureError::Network("script exhausted".into()));
        }
        Ok(responses.remove(0))
    }
}

fn response(status: u16) -> ConnectorResponse {
    ConnectorResponse {
        status: HttpStatus::new(status),
        body: Vec::new(),
        location: None,
        content_encoding: None,
        content_encoding_count: 0,
        content_type: None,
    }
}

fn body(status: u16, bytes: &[u8]) -> ConnectorResponse {
    ConnectorResponse {
        body: bytes.to_vec(),
        ..response(status)
    }
}

fn redirect(status: u16, location: &str) -> ConnectorResponse {
    ConnectorResponse {
        location: Some(location.as_bytes().to_vec()),
        ..response(status)
    }
}

fn public_resolver() -> FixedAddresses {
    FixedAddresses(vec![IpAddr::from([93, 184, 216, 34])])
}

fn run_with(
    url: &str,
    resolver: &dyn AddressResolver,
    connector: &dyn PinnedConnector,
) -> Result<FetchOutcome, FetchError> {
    let clock = FixedClock::new();
    let target = normalize(url).expect("the test url is valid");
    block_on(fetch(
        &clock,
        &target,
        &FetchOptions::default(),
        Transport { resolver, connector },
    ))
}

fn run(url: &str, connector: &dyn PinnedConnector) -> Result<FetchOutcome, FetchError> {
    run_with(url, &public_resolver(), connector)
}

fn gzip(plain: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), FlateLevel::default());
    encoder.write_all(plain).expect("writing to a vec cannot fail");
    encoder.finish().expect("writing to a vec cannot fail")
}

fn zlib(plain: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), FlateLevel::default());
    encoder.write_all(plain).expect("writing to a vec cannot fail");
    encoder.finish().expect("writing to a vec cannot fail")
}

fn success(outcome: Result<FetchOutcome, FetchError>) -> FetchSuccess {
    match outcome {
        Ok(FetchOutcome::Success(success)) => success,
        other => panic!("expected a page, got {other:?}"),
    }
}

fn failure(outcome: Result<FetchOutcome, FetchError>) -> ResponseFailure {
    match outcome {
        Ok(FetchOutcome::Failure(failure)) => failure,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn a_plain_two_hundred_comes_back_as_the_page_that_was_asked_for() {
    let connector = Scripted::of(vec![ConnectorResponse {
        content_type: Some(b"text/html".to_vec()),
        ..body(200, b"<p>hi</p>")
    }]);
    let page = success(run("https://example.com/doc", &connector));

    assert_eq!(page.final_url, "https://example.com/doc");
    assert_eq!(page.status, HttpStatus::new(200));
    assert_eq!(page.body, b"<p>hi</p>");
    assert_eq!(page.content_type.as_deref(), Some(&b"text/html"[..]));
}

#[test]
fn every_success_status_is_a_page_and_everything_else_is_a_failure() {
    for status in [200_u16, 201, 204, 299] {
        let connector = Scripted::of(vec![body(status, b"ok")]);
        assert_eq!(success(run("https://example.com/", &connector)).body, b"ok");
    }

    for status in [199_u16, 300, 404, 500] {
        let connector = Scripted::of(vec![body(status, b"nope")]);
        let refused = failure(run("https://example.com/", &connector));
        assert_eq!(refused.kind, ResponseFailureKind::NonSuccessStatus);
        assert_eq!(refused.status, HttpStatus::new(status));
        assert_eq!(refused.body, b"nope");
    }
}

#[test]
fn a_same_host_redirect_is_followed_and_the_final_url_is_the_one_reported() {
    let connector = Scripted::of(vec![redirect(301, "/moved"), body(200, b"landed")]);
    let page = success(run("https://example.com/start", &connector));

    assert_eq!(page.final_url, "https://example.com/moved");
    assert_eq!(page.body, b"landed");
}

#[test]
fn all_five_redirect_statuses_are_followed_and_no_other_status_is() {
    for status in [301_u16, 302, 303, 307, 308] {
        let connector = Scripted::of(vec![redirect(status, "/moved"), body(200, b"landed")]);
        assert_eq!(
            success(run("https://example.com/", &connector)).final_url,
            "https://example.com/moved"
        );
    }

    let connector = Scripted::of(vec![redirect(300, "/moved")]);
    assert_eq!(
        failure(run("https://example.com/", &connector)).kind,
        ResponseFailureKind::NonSuccessStatus
    );
}

#[test]
fn a_see_other_redirect_is_followed_like_the_other_same_host_redirects() {
    let connector = Scripted::of(vec![redirect(303, "/next"), body(200, b"next")]);
    let page = success(run("https://example.com/start", &connector));

    assert_eq!(page.final_url, "https://example.com/next");
    assert_eq!(page.body, b"next");
}

#[test]
fn a_redirect_to_another_host_is_handed_back_rather_than_followed() {
    let connector = Scripted::of(vec![redirect(302, "https://elsewhere.example/next")]);
    let outcome = run("https://example.com/", &connector);

    assert!(matches!(
        outcome,
        Ok(FetchOutcome::CrossHostRedirect(ref url)) if url == "https://elsewhere.example/next"
    ));
}

#[test]
fn a_redirect_with_no_location_is_an_error_rather_than_a_failure() {
    let connector = Scripted::of(vec![response(301)]);
    assert_eq!(
        run("https://example.com/", &connector),
        Err(FetchError::MissingRedirectLocation)
    );
}

#[test]
fn a_location_that_is_not_a_url_is_refused_by_name() {
    let connector = Scripted::of(vec![redirect(302, "https://localhost/next")]);
    assert_eq!(
        run("https://example.com/", &connector),
        Err(FetchError::Redirect(UrlRejectionError::MalformedLocation))
    );
}

#[test]
fn a_location_that_is_not_utf_eight_is_refused_as_malformed() {
    let connector = Scripted::of(vec![ConnectorResponse {
        location: Some(vec![b'/', 0xff, 0xfe]),
        ..response(302)
    }]);
    assert_eq!(
        run("https://example.com/", &connector),
        Err(FetchError::Redirect(UrlRejectionError::MalformedLocation))
    );
}

#[test]
fn a_redirect_that_never_settles_stops_after_the_hop_limit() {
    let connector = Scripted::repeating(redirect(302, "/loop"));
    assert_eq!(
        run("https://example.com/", &connector),
        Err(FetchError::RedirectLimitExceeded)
    );

    let hops = connector.seen.lock().expect("test fixture poisoned").urls.len();
    assert_eq!(hops, MAX_REDIRECT_HOPS + 1);
}

#[test]
fn a_resolver_answering_with_a_private_address_stops_the_fetch() {
    let resolver = FixedAddresses(vec![IpAddr::from([127, 0, 0, 1])]);
    let connector = Scripted::of(vec![body(200, b"never read")]);
    assert_eq!(
        run_with("https://example.com/", &resolver, &connector),
        Err(FetchError::NonPublicDnsAnswer)
    );
    assert!(connector.seen.lock().expect("test fixture poisoned").urls.is_empty());
}

#[test]
fn one_private_address_among_public_ones_stops_the_fetch() {
    let resolver = FixedAddresses(vec![IpAddr::from([93, 184, 216, 34]), IpAddr::from([10, 0, 0, 1])]);
    let connector = Scripted::of(vec![body(200, b"never read")]);
    assert_eq!(
        run_with("https://example.com/", &resolver, &connector),
        Err(FetchError::NonPublicDnsAnswer)
    );
}

#[test]
fn an_empty_resolver_answer_is_its_own_error() {
    let connector = Scripted::of(vec![body(200, b"never read")]);
    assert_eq!(
        run_with("https://example.com/", &NoAddresses, &connector),
        Err(FetchError::NoAddressReturned)
    );
}

#[test]
fn a_resolver_failure_travels_out_as_a_transport_failure() {
    let connector = Scripted::of(vec![body(200, b"never read")]);
    assert_eq!(
        run_with("https://example.com/", &RefusingResolver, &connector),
        Err(FetchError::Transport(TransportFailureError::Network("no dns".into())))
    );
}

#[test]
fn a_literal_address_is_dialled_without_asking_a_resolver() {
    let connector = Scripted::of(vec![body(200, b"direct")]);
    assert_eq!(
        success(run_with("https://93.184.216.34/", &RefusingResolver, &connector)).body,
        b"direct"
    );

    let seen = connector.seen.lock().expect("test fixture poisoned");
    assert_eq!(seen.addresses[0], vec![IpAddr::from([93, 184, 216, 34])]);
}

#[test]
fn the_connector_is_pinned_to_the_addresses_that_were_admitted() {
    let connector = Scripted::of(vec![body(200, b"ok")]);
    let _ = run("https://example.com/", &connector);

    let seen = connector.seen.lock().expect("test fixture poisoned");
    assert_eq!(seen.addresses[0], vec![IpAddr::from([93, 184, 216, 34])]);
    assert_eq!(seen.server_names[0], "example.com");
}

#[test]
fn the_host_header_carries_a_port_only_when_the_url_named_one() {
    let connector = Scripted::of(vec![body(200, b"ok")]);
    let _ = run("https://example.com/", &connector);
    assert_eq!(
        connector.seen.lock().expect("test fixture poisoned").host_headers[0],
        "example.com"
    );

    let connector = Scripted::of(vec![body(200, b"ok")]);
    let _ = run("https://example.com:8443/", &connector);
    assert_eq!(
        connector.seen.lock().expect("test fixture poisoned").host_headers[0],
        "example.com:8443"
    );
}

#[test]
fn an_ipv6_host_is_bracketed_in_the_header_so_its_colons_are_not_a_port() {
    assert_eq!(host_for_header("2606:4700:4700::1111"), "[2606:4700:4700::1111]");
    assert_eq!(host_for_header("example.com"), "example.com");
}

#[test]
fn every_coding_the_fetcher_accepts_is_read_case_insensitively() {
    assert_eq!(parse_content_encoding(b"IDENTITY"), Some(ContentEncoding::Identity));
    assert_eq!(
        parse_content_encoding(b"GzIp"),
        Some(ContentEncoding::Compressed(Compression::Gzip))
    );
    assert_eq!(
        parse_content_encoding(b"deflate"),
        Some(ContentEncoding::Compressed(Compression::Deflate))
    );
    assert_eq!(
        parse_content_encoding(b"zstd"),
        Some(ContentEncoding::Compressed(Compression::Zstd))
    );
    assert_eq!(parse_content_encoding(b"br"), None);
    assert_eq!(parse_content_encoding(b""), None);
}

#[test]
fn each_accepted_coding_round_trips_back_to_the_bytes_that_were_sent() {
    for (encoding, encoded) in [
        (&b"gzip"[..], gzip(b"hello")),
        (&b"deflate"[..], zlib(b"hello")),
        (&b"zstd"[..], ZSTD_HELLO.to_vec()),
    ] {
        let connector = Scripted::of(vec![ConnectorResponse {
            content_encoding: Some(encoding.to_vec()),
            content_encoding_count: 1,
            ..body(200, &encoded)
        }]);
        assert_eq!(success(run("https://example.com/", &connector)).body, b"hello");
    }
}

#[test]
fn an_identity_encoding_field_leaves_the_body_alone() {
    let connector = Scripted::of(vec![ConnectorResponse {
        content_encoding: Some(b"identity".to_vec()),
        content_encoding_count: 1,
        ..body(200, b"plain")
    }]);
    assert_eq!(success(run("https://example.com/", &connector)).body, b"plain");
}

#[test]
fn a_coding_the_fetcher_will_not_decode_is_reported_with_what_the_server_said() {
    let connector = Scripted::of(vec![ConnectorResponse {
        content_encoding: Some(b"br".to_vec()),
        content_encoding_count: 1,
        ..body(200, b"\x00\x01")
    }]);
    let refused = failure(run("https://example.com/", &connector));

    assert_eq!(refused.kind, ResponseFailureKind::UnexpectedContentEncoding);
    assert_eq!(refused.content_encoding.as_deref(), Some(&b"br"[..]));
    assert!(refused.body.is_empty());
}

#[test]
fn more_than_one_encoding_field_is_refused_without_guessing_which_applied() {
    let connector = Scripted::of(vec![ConnectorResponse {
        content_encoding: None,
        content_encoding_count: 2,
        ..body(200, b"anything")
    }]);
    let refused = failure(run("https://example.com/", &connector));

    assert_eq!(refused.kind, ResponseFailureKind::UnexpectedContentEncoding);
    assert_eq!(refused.content_encoding.as_deref(), Some(MULTIPLE_ENCODINGS));
}

#[test]
fn a_compressed_body_on_a_non_success_status_is_never_decoded() {
    let connector = Scripted::of(vec![ConnectorResponse {
        content_encoding: Some(b"gzip".to_vec()),
        content_encoding_count: 1,
        ..body(500, &gzip(b"an error page"))
    }]);
    let refused = failure(run("https://example.com/", &connector));

    assert_eq!(refused.kind, ResponseFailureKind::UnexpectedContentEncoding);
    assert_eq!(refused.status, HttpStatus::new(500));
    assert_eq!(refused.content_encoding.as_deref(), Some(&b"gzip"[..]));
}

#[test]
fn bytes_that_are_not_what_the_coding_promised_are_a_refusal_not_a_crash() {
    let connector = Scripted::of(vec![ConnectorResponse {
        content_encoding: Some(b"gzip".to_vec()),
        content_encoding_count: 1,
        ..body(200, b"not gzip at all")
    }]);
    assert_eq!(
        failure(run("https://example.com/", &connector)).kind,
        ResponseFailureKind::UnexpectedContentEncoding
    );
}

#[test]
fn a_decoded_body_is_kept_at_the_cap_and_refused_one_byte_past_it() {
    let encoded = gzip(b"0123456789");

    assert_eq!(
        decode_content_encoding(Compression::Gzip, &encoded, 10),
        Ok(b"0123456789".to_vec())
    );
    assert_eq!(
        decode_content_encoding(Compression::Gzip, &encoded, 9),
        Err(DecodeFailureError::TooLarge)
    );
}

#[test]
fn a_body_over_the_cap_ends_the_fetch_rather_than_being_reported_as_a_page() {
    let clock = FixedClock::new();
    let target = normalize("https://example.com/").expect("the test url is valid");
    let connector = Scripted::of(vec![ConnectorResponse {
        content_encoding: Some(b"gzip".to_vec()),
        content_encoding_count: 1,
        ..body(200, &gzip(b"0123456789"))
    }]);
    let options = FetchOptions {
        max_body_bytes: Some(4),
        ..FetchOptions::default()
    };

    let outcome = block_on(fetch(
        &clock,
        &target,
        &options,
        Transport {
            resolver: &public_resolver(),
            connector: &connector,
        },
    ));
    assert_eq!(outcome, Err(FetchError::BodyTooLarge));
}

#[test]
fn a_cap_left_alone_and_a_cap_zeroed_are_the_same_fetch() {
    assert_eq!(FetchOptions::default().body_cap(), MAX_BODY_BYTES);
    assert_eq!(
        FetchOptions {
            max_body_bytes: Some(0),
            ..FetchOptions::default()
        }
        .body_cap(),
        MAX_BODY_BYTES
    );
    assert_eq!(
        FetchOptions {
            max_body_bytes: Some(64),
            ..FetchOptions::default()
        }
        .body_cap(),
        64
    );
}

#[test]
fn a_hop_gets_a_deadline_even_when_the_caller_named_none() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(5));

    let hop = FetchOptions::default().for_hop(&clock);
    assert_eq!(
        hop.deadline,
        Some(Deadline {
            at: Duration::from_secs(5) + DEFAULT_HOP_TIMEOUT
        })
    );
}

#[test]
fn a_deadline_the_caller_named_is_the_one_the_hop_runs_under() {
    let clock = FixedClock::new();
    let deadline = Deadline {
        at: Duration::from_secs(1),
    };
    let hop = FetchOptions {
        deadline: Some(deadline),
        ..FetchOptions::default()
    }
    .for_hop(&clock);

    assert_eq!(hop.deadline, Some(deadline));
}

#[test]
fn the_control_check_answers_for_cancellation_before_it_answers_for_time() {
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let options = FetchOptions {
        deadline: Some(Deadline {
            at: Duration::from_secs(1),
        }),
        cancel: Some(cancel.clone()),
        ..FetchOptions::default()
    };

    assert_eq!(options.check_control(&clock), Ok(()));

    clock.advance(Duration::from_secs(2));
    assert_eq!(options.check_control(&clock), Err(TransportFailureError::Timeout));

    cancel.cancel();
    assert_eq!(options.check_control(&clock), Err(TransportFailureError::Cancelled));
}

#[test]
fn options_with_neither_a_deadline_nor_a_token_never_stop_a_fetch() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(60 * 60));
    assert_eq!(FetchOptions::default().check_control(&clock), Ok(()));
}
