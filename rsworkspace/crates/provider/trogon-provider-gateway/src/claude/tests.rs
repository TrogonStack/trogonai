use super::*;
use crate::cli::{Cli, Command};
use axum::http::{HeaderMap, HeaderValue, Method};
use clap::Parser;
use tower::ServiceExt;

#[test]
fn local_command_does_not_take_an_upstream_or_an_external_bind_address() {
    let parse = |extra: &[&str]| Cli::try_parse_from(["trogon-provider-gateway", "serve-claude"].iter().chain(extra));
    let port = |args: &[&str]| match parse(args).unwrap().command.unwrap() {
        Command::ServeClaude { port } => port.get(),
        _ => panic!("expected serve-claude"),
    };
    assert_eq!(port(&[]), 8318);
    assert_eq!(port(&["--port", "8123"]), 8123);
    for invalid in [
        ["--port", "0"],
        ["--host", "0.0.0.0"],
        ["--upstream", "https://other.example"],
    ] {
        assert!(parse(&invalid).is_err());
    }
}

#[test]
fn only_the_two_inference_paths_can_reach_the_fixed_destination() {
    for path in [
        "/v1/messages",
        "/v1/messages?beta=true",
        "/v1/messages/count_tokens?beta=true",
    ] {
        assert_eq!(
            destination(&path.parse().unwrap()).unwrap(),
            format!("https://api.anthropic.com{path}")
        );
    }
    for path in [
        "//other.example/v1/messages",
        "https://other.example/v1/messages",
        "/v1/messages/../other",
        "/v1/messages?beta=true&beta=true",
        "/v1/messages?next=other",
        "/auth/provider/callback",
    ] {
        assert!(destination(&path.parse().unwrap()).is_err());
    }
}

fn request_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8318"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer fixture"));
    headers
}

#[test]
fn admission_is_per_request_and_rejects_ambiguous_credentials_and_browser_posts() {
    let authority = "127.0.0.1:8318";
    let mut valid = request_headers();
    valid.insert(header::COOKIE, HeaderValue::from_static("ignored"));
    valid.insert("forwarded", HeaderValue::from_static("ignored"));
    valid.append("anthropic-beta", HeaderValue::from_static("one"));
    valid.append("anthropic-beta", HeaderValue::from_static("two"));
    let admitted = headers::request(&valid, authority).unwrap();
    assert!(admitted[header::AUTHORIZATION].is_sensitive());
    assert_eq!(admitted.get_all("anthropic-beta").iter().count(), 2);
    for excluded in ["host", "cookie", "forwarded"] {
        assert!(!admitted.contains_key(excluded));
    }
    for name in ["host", "authorization", "anthropic-version", "content-type"] {
        let mut missing = valid.clone();
        missing.remove(name);
        assert!(headers::request(&missing, authority).is_err());
    }
    for name in [
        "host",
        "authorization",
        "x-api-key",
        "origin",
        "sec-fetch-site",
        "content-encoding",
        "content-type",
        "anthropic-version",
    ] {
        let mut extra = valid.clone();
        extra.append(name, HeaderValue::from_static("other"));
        assert!(headers::request(&extra, authority).is_err());
    }
    assert!(headers::request(&valid, "127.0.0.1:9000").is_err());
}

#[tokio::test]
async fn local_service_does_not_mount_console_or_change_the_default_listener() {
    trogon_std::tls::install_default_crypto_provider();
    let app = router(transport().build().unwrap(), 8318);
    for (method, uri, expected) in [
        (Method::HEAD, "/api/hello", StatusCode::NO_CONTENT),
        (Method::POST, "/v1/messages", StatusCode::UNAUTHORIZED),
        (Method::POST, "/v1/messages/count_tokens", StatusCode::UNAUTHORIZED),
        (Method::GET, "/v1/messages", StatusCode::METHOD_NOT_ALLOWED),
        (Method::POST, "/auth/provider/connect", StatusCode::NOT_FOUND),
        (Method::POST, "/v1/responses", StatusCode::NOT_FOUND),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:8318")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
    }
}

mod stream_tests;
