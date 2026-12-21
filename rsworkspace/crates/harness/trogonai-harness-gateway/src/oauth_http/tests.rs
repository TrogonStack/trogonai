use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_executor::block_on;
use trogonai_harness_auth::transport::Disposition;
use trogonai_harness_host::http::{HttpError, HttpResponse};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_types::Credential;

use super::*;

/// A transport answering with a canned body and keeping what it was asked.
struct Scripted {
    status: u16,
    body: Vec<u8>,
    seen: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Scripted {
    fn answering(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn only_request(&self) -> HttpRequest {
        let seen = self.seen.lock().expect("no panicking test");
        assert_eq!(seen.len(), 1, "expected exactly one request");
        seen[0].clone()
    }
}

#[async_trait]
impl HttpTransport for Scripted {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.seen.lock().expect("no panicking test").push(request);
        let chunks = self
            .body
            .chunks(7)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>();
        Ok(HttpResponse {
            status: self.status,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

/// A transport that never answers, so the deadline is the only way out.
struct Silent;

#[async_trait]
impl HttpTransport for Silent {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        std::future::pending().await
    }
}

fn timer() -> Arc<dyn Timer> {
    Arc::new(FixedTimer::on(FixedClock::new()))
}

fn discovery() -> Request<'static> {
    Request {
        method: Method::Get,
        url: "https://issuer.test/.well-known/openid-configuration",
        payload: None,
        authorization: None,
        deadline: None,
    }
}

#[test]
fn an_issuer_that_answers_hands_the_body_to_the_flow() {
    let http = Scripted::answering(200, r#"{"device_code":"abc"}"#);
    let transport = HostOAuthTransport::new(http, timer());

    let response = block_on(transport.execute(discovery())).expect("the issuer answered");

    assert_eq!(response.disposition(), Disposition::Accepted);
    assert_eq!(response.body().expose_text(), r#"{"device_code":"abc"}"#);
    assert_eq!(
        transport.http.only_request().redirects,
        trogonai_harness_host::Redirects::Returned,
        "credential-bearing issuer requests must never follow a redirect"
    );
}

#[test]
fn an_issuer_that_refuses_still_hands_over_the_body_that_says_why() {
    let http = Scripted::answering(400, r#"{"error":"authorization_pending"}"#);
    let transport = HostOAuthTransport::new(http, timer());

    let response = block_on(transport.execute(discovery())).expect("the issuer answered");

    assert_eq!(response.disposition(), Disposition::Rejected);
    assert_eq!(response.body().expose_text(), r#"{"error":"authorization_pending"}"#);
}

#[test]
fn a_posted_form_says_it_is_a_form() {
    let http = Scripted::answering(200, "{}");
    let request = Request {
        method: Method::PostForm,
        url: "https://issuer.test/token",
        payload: Some("grant_type=device_code"),
        authorization: None,
        deadline: None,
    };
    let transport = HostOAuthTransport::new(http, timer());

    block_on(transport.execute(request)).expect("the issuer answered");

    let sent = transport.http.only_request();
    assert_eq!(sent.method, HttpMethod::Post);
    assert_eq!(
        sent.headers.get("content-type").map(String::as_str),
        Some(FORM_CONTENT_TYPE)
    );
    assert_eq!(sent.body.as_deref(), Some("grant_type=device_code".as_bytes()));
}

#[test]
fn posted_json_is_sent_as_json() {
    let http = Scripted::answering(200, "{}");
    let request = Request {
        method: Method::PostJson,
        url: "https://issuer.test/token",
        payload: Some(r#"{"grant_type":"refresh_token"}"#),
        authorization: None,
        deadline: None,
    };
    let transport = HostOAuthTransport::new(http, timer());

    block_on(transport.execute(request)).expect("the issuer answered");

    let sent = transport.http.only_request();
    assert_eq!(sent.method, HttpMethod::Post);
    assert_eq!(
        sent.headers.get("content-type").map(String::as_str),
        Some(JSON_CONTENT_TYPE)
    );
    assert_eq!(
        sent.body.as_deref(),
        Some(r#"{"grant_type":"refresh_token"}"#.as_bytes())
    );
}

#[test]
fn a_read_that_only_a_bearer_may_make_carries_one() {
    let http = Scripted::answering(200, "{}");
    let credential = Credential::new("sk-test-secret").expect("a credential");
    let request = Request {
        method: Method::Get,
        url: "https://issuer.test/teams",
        payload: None,
        authorization: Some(Authorization::Bearer(&credential)),
        deadline: None,
    };
    let transport = HostOAuthTransport::new(http, timer());

    block_on(transport.execute(request)).expect("the issuer answered");

    assert_eq!(
        transport
            .http
            .only_request()
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer sk-test-secret")
    );
}

#[test]
fn a_preformatted_authorization_value_reaches_the_http_transport_unchanged() {
    let http = Scripted::answering(200, "{}");
    let request = Request {
        method: Method::Get,
        url: "https://issuer.test/userinfo",
        payload: None,
        authorization: Some(Authorization::Preformatted("DPoP proof")),
        deadline: None,
    };
    let transport = HostOAuthTransport::new(http, timer());

    block_on(transport.execute(request)).expect("the issuer answered");

    assert_eq!(
        transport
            .http
            .only_request()
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("DPoP proof")
    );
}

#[test]
fn trogonai_names_itself_to_the_issuer_and_asks_for_nothing_it_cannot_measure() {
    let http = Scripted::answering(200, "{}");
    let transport = HostOAuthTransport::new(http, timer());

    block_on(transport.execute(discovery())).expect("the issuer answered");

    let sent = transport.http.only_request();
    assert_eq!(sent.headers.get("user-agent").map(String::as_str), Some(USER_AGENT));
    assert!(!sent.headers.contains_key("accept-encoding"));
}

#[test]
fn an_answer_larger_than_trogonai_will_hold_is_refused_rather_than_truncated() {
    let http = Scripted::answering(200, vec![b'x'; MAX_OAUTH_RESPONSE_BYTES + 1]);
    let transport = HostOAuthTransport::new(http, timer());

    let failure = block_on(transport.execute(discovery())).expect_err("too large to read");

    assert_eq!(failure, TransportError::Failed(RESPONSE_TOO_LARGE.to_owned()));
}

#[test]
fn an_issuer_that_never_answers_ends_at_the_deadline() {
    let transport = HostOAuthTransport::new(Silent, timer());

    let failure = block_on(transport.execute(discovery())).expect_err("nobody answered");

    assert_eq!(failure, TransportError::Failed(DEADLINE_PASSED.to_owned()));
}
