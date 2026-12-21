use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_auth::secret::SecretBytes;
use trogonai_harness_auth::transport::{Authorization, Method, OAuthTransport, Request, Response, TransportError};
use trogonai_harness_auth::{ISSUER, TeamsError, fetch_teams};
use trogonai_harness_types::Credential;

const LIST: &str = r#"{"teams":[{"id":"team_acme","slug":"acme","name":"Acme"}]}"#;

#[derive(Debug)]
struct Endpoint {
    body: &'static str,
    accepted: bool,
    seen: Mutex<Vec<(String, Option<String>)>>,
}

impl Endpoint {
    fn answering(body: &'static str) -> Self {
        Self {
            body,
            accepted: true,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn refusing() -> Self {
        Self {
            accepted: false,
            ..Self::answering("{}")
        }
    }

    fn seen(&self) -> Vec<(String, Option<String>)> {
        self.seen.lock().expect("transport poisoned").clone()
    }
}

#[async_trait]
impl OAuthTransport for Endpoint {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        assert_eq!(request.method, Method::Get);
        self.seen.lock().expect("transport poisoned").push((
            request.url.to_owned(),
            request.authorization.map(|authorization| match authorization {
                Authorization::Bearer(token) => token.expose().to_owned(),
                Authorization::Preformatted(value) => value.to_owned(),
            }),
        ));
        let body = SecretBytes::from_text(self.body);
        if self.accepted {
            Ok(Response::accepted(body))
        } else {
            Ok(Response::rejected(body))
        }
    }
}

fn token() -> Credential {
    Credential::new("access").expect("a non-empty token")
}

#[test]
fn the_teams_request_carries_the_session_token_to_the_public_endpoint() {
    let endpoint = Endpoint::answering(LIST);

    let teams = futures_executor::block_on(fetch_teams(&endpoint, &token(), ISSUER)).expect("a list of teams");

    assert_eq!(teams.len(), 1);
    assert_eq!(teams[0].slug(), "acme");
    assert_eq!(
        endpoint.seen(),
        vec![(
            trogonai_harness_auth::TEAMS_ENDPOINT.to_owned(),
            Some("access".to_owned())
        )]
    );
}

#[test]
fn an_end_to_end_issuer_is_asked_for_its_own_teams_rather_than_the_public_ones() {
    let endpoint = Endpoint::answering(LIST);

    futures_executor::block_on(fetch_teams(&endpoint, &token(), "http://127.0.0.1:4010")).expect("a list of teams");

    assert_eq!(endpoint.seen()[0].0, "http://127.0.0.1:4010/v2/teams");
}

#[test]
fn an_endpoint_that_refuses_is_not_read_as_an_empty_account() {
    let endpoint = Endpoint::refusing();

    let refusal = futures_executor::block_on(fetch_teams(&endpoint, &token(), ISSUER)).expect_err("a refused request");

    assert!(matches!(refusal, TeamsError::Refused));
}

#[test]
fn an_answer_that_is_not_a_list_of_teams_is_refused() {
    let endpoint = Endpoint::answering("not json");

    let refusal =
        futures_executor::block_on(fetch_teams(&endpoint, &token(), ISSUER)).expect_err("a body that is not a list");

    assert!(matches!(refusal, TeamsError::Malformed(_)));
}
