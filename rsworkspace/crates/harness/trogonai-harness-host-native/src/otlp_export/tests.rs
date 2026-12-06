use super::*;

fn request(method: http::Method, uri: &str) -> http::Request<HttpBody> {
    http::Request::builder()
        .method(method)
        .uri(uri)
        .body(
            http_body_util::Empty::<Bytes>::new()
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .expect("a request")
}

fn grant() -> CollectorGrant {
    CollectorGrant::for_endpoints([
        "https://collector.example/v1/traces",
        "http://127.0.0.1:4318/v1/metrics",
    ])
    .expect("two endpoints")
}

#[test]
fn a_post_to_a_configured_origin_is_admitted_on_any_path() {
    let grant = grant();
    assert!(grant.admits(&request(http::Method::POST, "https://collector.example/v1/logs")));
    assert!(grant.admits(&request(http::Method::POST, "http://127.0.0.1:4318/v1/traces")));
}

#[test]
fn anything_but_a_post_to_a_configured_origin_is_denied() {
    let grant = grant();
    assert!(!grant.admits(&request(http::Method::GET, "https://collector.example/v1/traces")));
    assert!(!grant.admits(&request(http::Method::POST, "https://elsewhere.example/v1/traces")));
    assert!(!grant.admits(&request(http::Method::POST, "http://collector.example/v1/traces")));
    assert!(!grant.admits(&request(http::Method::POST, "http://127.0.0.1:4319/v1/traces")));
}

#[test]
fn plain_http_is_supported_only_when_a_configured_endpoint_uses_it() {
    let mut secure_only = CollectorGrant::for_endpoints(["https://collector.example/v1/traces"]).unwrap();
    assert!(secure_only.is_supported_scheme(&http::uri::Scheme::HTTPS));
    assert!(!secure_only.is_supported_scheme(&http::uri::Scheme::HTTP));
    assert!(CollectorGrant::for_endpoints(["https://user:secret@collector.example/"]).is_err());
}

#[test]
fn an_https_client_can_be_built_once_the_exporter_installs_a_provider() {
    // Both rustls providers are compiled into this binary, as into the agent,
    // so without a process default this builder panics.
    install_tls_provider();

    let _config = rustls::ClientConfig::builder();
    assert!(rustls::crypto::CryptoProvider::get_default().is_some());
}
