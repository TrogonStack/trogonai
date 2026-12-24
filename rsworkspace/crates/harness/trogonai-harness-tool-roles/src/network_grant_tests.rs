use std::pin::Pin;

use http_body_util::Empty;

use super::*;

fn request(uri: &str) -> http::Request<HttpBody> {
    http::Request::builder()
        .uri(uri)
        .body(Empty::new().map_err(|never| match never {}).boxed_unsync())
        .expect("valid request")
}

async fn send(grant: &mut NetworkGrant, uri: &str) -> HttpOutcome {
    Pin::from(grant.send_request(request(uri), None, Box::new(async { Ok(()) }))).await
}

#[test]
fn only_https_is_ever_supported() {
    let mut grant = NetworkGrant::any_host();
    assert!(grant.is_supported_scheme(&Scheme::HTTPS));
    assert!(!grant.is_supported_scheme(&Scheme::HTTP));
}

#[test]
fn a_named_grant_matches_hosts_without_regard_to_case() {
    let grant = NetworkGrant::to_hosts(["API.Example"]);
    assert!(grant.allows("api.example"));
    assert!(grant.allows("Api.Example"));
    assert!(!grant.allows("api.example.evil"));
    assert!(!grant.allows("sub.api.example"));

    let grant = grant.and_host("models.example").expect("named grants grow");
    assert!(grant.allows("models.example"));
    assert_eq!(NetworkGrant::any_host().and_host("x"), None);
    assert!(NetworkGrant::any_host().allows("anything.example"));
}

#[tokio::test]
async fn a_request_outside_the_grant_is_denied_before_any_connection() {
    let mut grant = NetworkGrant::to_hosts(["api.example"]);
    for uri in [
        "https://other.example/v1",
        "https://api.example.evil/v1",
        "https://sub.api.example/v1",
        "/no-authority",
    ] {
        let error = send(&mut grant, uri).await.err().expect("denied");
        assert!(matches!(error, HttpError::HttpRequestDenied), "{uri}");
    }
}
