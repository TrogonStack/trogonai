use super::{Authorization, Disposition, Method, NoOAuthTransport, OAuthTransport, Request, Response, TransportError};
use crate::secret::SecretBytes;

#[test]
fn a_response_hands_over_its_body_once() {
    let response = Response::accepted(SecretBytes::from_text("secret"));
    assert_eq!(response.disposition(), Disposition::Accepted);
    assert_eq!(response.body().expose_text(), "secret");
    let body = response.into_body();
    assert_eq!(body.expose_text(), "secret");
}

#[test]
fn a_host_with_no_transport_refuses_before_the_request_is_built() {
    let request = Request {
        method: Method::Get,
        url: "https://issuer.test/.well-known/openid-configuration",
        payload: None,
        authorization: None,
        deadline: None,
    };
    let outcome = futures_executor::block_on(NoOAuthTransport.execute(request));
    assert_eq!(outcome.unwrap_err(), TransportError::Unavailable);
}

#[test]
fn a_preformatted_authorization_value_is_redacted_from_request_diagnostics() {
    let request = Request {
        method: Method::Get,
        url: "https://issuer.test/userinfo",
        payload: None,
        authorization: Some(Authorization::Preformatted("Bearer secret")),
        deadline: None,
    };

    let diagnostic = format!("{request:?}");

    assert!(diagnostic.contains("Preformatted(<redacted>)"));
    assert!(!diagnostic.contains("Bearer secret"));
}
