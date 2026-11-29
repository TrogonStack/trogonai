//! What each step of the device authorization flow puts on the wire, and what it
//! makes of what comes back.

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_auth::{
    Disposition, Metadata, Method, NoOAuthTransport, OAuthError, OAuthTransport, PollResult, Request, Response,
    SecretBytes, TokenTypeHint, TransportError, discover, poll_device_token, refresh_token,
    request_device_authorization, revoke_token,
};
use trogonai_harness_types::Credential;

/// What the transport was asked to send.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    method: Method,
    url: String,
    payload: Option<String>,
    deadline: Option<Duration>,
}

/// A transport that records the request and answers with what it was built with.
struct Probe {
    disposition: Disposition,
    body: String,
    sent: Mutex<Option<Sent>>,
}

impl Probe {
    fn accepting(body: &str) -> Self {
        Self {
            disposition: Disposition::Accepted,
            body: body.to_owned(),
            sent: Mutex::new(None),
        }
    }

    fn refusing(body: &str) -> Self {
        Self {
            disposition: Disposition::Rejected,
            body: body.to_owned(),
            sent: Mutex::new(None),
        }
    }

    fn sent(&self) -> Sent {
        self.sent
            .lock()
            .expect("no test poisons the probe")
            .clone()
            .expect("the step under test sent a request")
    }
}

#[async_trait]
impl OAuthTransport for Probe {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        *self.sent.lock().expect("no test poisons the probe") = Some(Sent {
            method: request.method,
            url: request.url.to_owned(),
            payload: request.payload.map(str::to_owned),
            deadline: request.deadline,
        });
        let body = SecretBytes::from_text(&self.body);
        Ok(match self.disposition {
            Disposition::Accepted => Response::accepted(body),
            Disposition::Rejected => Response::rejected(body),
        })
    }
}

fn metadata() -> Metadata {
    Metadata {
        issuer: "https://issuer.test".to_owned(),
        device_authorization_endpoint: "https://issuer.test/device".to_owned(),
        token_endpoint: "https://issuer.test/token".to_owned(),
        revocation_endpoint: Some("https://issuer.test/revoke".to_owned()),
    }
}

fn secret(value: &str) -> Credential {
    Credential::new(value).expect("a static secret is not empty")
}

const DISCOVERY: &str = r#"{"issuer":"https://issuer.test",
    "device_authorization_endpoint":"https://issuer.test/device",
    "token_endpoint":"https://issuer.test/token"}"#;

const GRANT: &str = r#"{"access_token":"access","refresh_token":"refresh","expires_in":3600,
    "scope":"openid offline_access","token_type":"Bearer"}"#;

#[test]
fn discovery_reads_the_well_known_document_beside_the_issuer() {
    let probe = Probe::accepting(DISCOVERY);

    let metadata = futures_executor::block_on(discover(&probe, "https://issuer.test"))
        .expect("the document names the issuer that was asked");

    assert_eq!(
        probe.sent(),
        Sent {
            method: Method::Get,
            url: "https://issuer.test/.well-known/openid-configuration".to_owned(),
            payload: None,
            deadline: None,
        }
    );
    assert_eq!(metadata.token_endpoint, "https://issuer.test/token");
}

#[test]
fn a_document_that_names_another_issuer_is_refused() {
    // A token minted for one issuer and sent to another is the mixup this
    // check exists to prevent, so a document that does not agree about who
    // wrote it is fatal rather than a warning.
    let probe = Probe::accepting(DISCOVERY);

    let outcome = futures_executor::block_on(discover(&probe, "https://issuer.test/"));

    assert_eq!(outcome, Err(OAuthError::InvalidIssuer));
}

#[test]
fn asking_for_a_device_code_posts_the_client_and_the_scopes_it_wants() {
    let probe = Probe::accepting(
        r#"{"device_code":"device","user_code":"CODE",
            "verification_uri":"https://issuer.test/verify","expires_in":600,"interval":5}"#,
    );

    let device = futures_executor::block_on(request_device_authorization(&probe, &metadata(), "client id"))
        .expect("a whole device authorization");

    assert_eq!(
        probe.sent(),
        Sent {
            method: Method::PostForm,
            url: "https://issuer.test/device".to_owned(),
            payload: Some("client_id=client%20id&scope=openid%20offline_access".to_owned()),
            deadline: None,
        }
    );
    assert_eq!(device.device_code.expose(), "device");
}

#[test]
fn polling_posts_the_device_code_under_the_deadline_it_was_given() {
    let probe = Probe::refusing(r#"{"error":"authorization_pending"}"#);

    let result = futures_executor::block_on(poll_device_token(
        &probe,
        &metadata(),
        "client",
        &secret("device"),
        Duration::from_millis(1),
    ))
    .expect("a pending authorization is an answer, not a failure");

    assert_eq!(
        probe.sent(),
        Sent {
            method: Method::PostForm,
            url: "https://issuer.test/token".to_owned(),
            payload: Some(
                "client_id=client&grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code\
                 &device_code=device"
                    .to_owned()
            ),
            deadline: Some(Duration::from_millis(1)),
        }
    );
    assert_eq!(result, PollResult::Pending);
}

#[test]
fn an_issuer_asking_for_a_slower_poll_is_answered_rather_than_abandoned() {
    let probe = Probe::refusing(r#"{"error":"slow_down"}"#);

    let result = futures_executor::block_on(poll_device_token(
        &probe,
        &metadata(),
        "client",
        &secret("device"),
        Duration::from_secs(1),
    ))
    .expect("slowing down is an answer");

    assert_eq!(result, PollResult::SlowDown);
}

#[test]
fn a_poll_that_finds_the_grant_answers_with_it() {
    let probe = Probe::accepting(GRANT);

    let result = futures_executor::block_on(poll_device_token(
        &probe,
        &metadata(),
        "client",
        &secret("device"),
        Duration::from_secs(1),
    ))
    .expect("the person finished at the verification page");

    let PollResult::Success(token) = result else {
        panic!("an accepted poll is a grant: {result:?}");
    };
    assert_eq!(token.access_token.expose(), "access");
    assert_eq!(token.expires_in_seconds, 3600);
}

#[test]
fn a_refusal_the_flow_cannot_wait_out_stops_the_poll() {
    for (body, expected) in [
        (r#"{"error":"access_denied"}"#, OAuthError::AccessDenied),
        (r#"{"error":"expired_token"}"#, OAuthError::ExpiredToken),
        (r#"{"error":"invalid_client"}"#, OAuthError::InvalidClient),
        (r#"{"error":"whatever"}"#, OAuthError::RequestFailed),
    ] {
        let probe = Probe::refusing(body);

        let outcome = futures_executor::block_on(poll_device_token(
            &probe,
            &metadata(),
            "client",
            &secret("device"),
            Duration::from_secs(1),
        ));

        assert_eq!(outcome, Err(expected), "polling answered {body}");
    }
}

#[test]
fn refreshing_trades_the_refresh_token_at_the_token_endpoint() {
    let probe = Probe::accepting(GRANT);

    let token = futures_executor::block_on(refresh_token(&probe, &metadata(), "client", &secret("stored refresh")))
        .expect("a whole grant");

    assert_eq!(
        probe.sent(),
        Sent {
            method: Method::PostForm,
            url: "https://issuer.test/token".to_owned(),
            payload: Some("client_id=client&grant_type=refresh_token&refresh_token=stored%20refresh".to_owned()),
            deadline: None,
        }
    );
    assert_eq!(token.access_token.expose(), "access");
}

#[test]
fn revoking_names_which_token_it_is_giving_up() {
    let probe = Probe::accepting("{}");

    futures_executor::block_on(revoke_token(
        &probe,
        "https://issuer.test/revoke",
        "client",
        &secret("access"),
        TokenTypeHint::AccessToken,
    ))
    .expect("the issuer accepted the revocation");

    assert_eq!(
        probe.sent(),
        Sent {
            method: Method::PostForm,
            url: "https://issuer.test/revoke".to_owned(),
            payload: Some("client_id=client&token=access&token_type_hint=access_token".to_owned()),
            deadline: None,
        }
    );
}

#[test]
fn a_revocation_the_issuer_refuses_is_reported_rather_than_assumed() {
    let probe = Probe::refusing(r#"{"error":"invalid_client"}"#);

    let outcome = futures_executor::block_on(revoke_token(
        &probe,
        "https://issuer.test/revoke",
        "client",
        &secret("refresh"),
        TokenTypeHint::RefreshToken,
    ));

    assert_eq!(outcome, Err(OAuthError::InvalidClient));
}

#[test]
fn a_host_with_no_transport_cannot_sign_in_and_says_so() {
    let outcome = futures_executor::block_on(discover(&NoOAuthTransport, "https://issuer.test"));

    assert_eq!(outcome, Err(OAuthError::Transport(TransportError::Unavailable)));
}
