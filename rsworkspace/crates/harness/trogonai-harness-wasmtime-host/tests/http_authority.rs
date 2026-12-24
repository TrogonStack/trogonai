//! Runtime upgrades must preserve the host's outbound HTTP authority boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::pin::Pin;

use bytes::Bytes;
use http::uri::Scheme;
use http_body_util::{BodyExt, Empty};
use trogonai_harness_wasmtime_host::{HostState, NetworkGrant};
use wasmtime_wasi_http::{Error, WasiBody, WasiHttpView};

fn request(uri: &str) -> http::Request<WasiBody> {
    http::Request::builder()
        .uri(uri)
        .body(Empty::<Bytes>::new().map_err(Error::from).boxed_unsync())
        .expect("valid request")
}

#[test]
fn an_ungranted_host_supports_no_outbound_http_scheme() {
    let mut state = HostState::denied();
    let view = state.http();

    assert!(!view.hooks.is_supported_scheme(&Scheme::HTTP));
    assert!(!view.hooks.is_supported_scheme(&Scheme::HTTPS));
}

#[test]
fn a_network_grant_never_enables_plain_http() {
    let mut state = HostState::denied().with_http_hooks(NetworkGrant::any_host());
    let view = state.http();

    assert!(view.hooks.is_supported_scheme(&Scheme::HTTPS));
    assert!(!view.hooks.is_supported_scheme(&Scheme::HTTP));
}

#[tokio::test]
async fn a_host_allowlist_denial_remains_typed_and_precedes_the_transport() {
    let mut state = HostState::denied().with_http_hooks(NetworkGrant::to_hosts(["api.example"]));

    for uri in [
        "https://other.example/v1",
        "https://api.example.evil/v1",
        "https://sub.api.example/v1",
        "/no-authority",
    ] {
        let operation = state
            .http()
            .hooks
            .send_request(request(uri), None, Box::new(async { Ok(()) }));
        let error = Pin::from(operation).await.err().expect("denied request");
        assert!(matches!(error, Error::HttpRequestDenied), "{uri}");
    }
}
