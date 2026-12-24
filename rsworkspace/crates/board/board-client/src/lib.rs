#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Typed clients and service contract for Board.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        constant_outside_constants_module,
        reason = "connectrpc-build emits RPC method specifications beside their generated bindings"
    )
)]
mod generated;
pub mod live_probe;
pub mod tasks;

pub use generated::trogonai;

use anyhow::{Context, Result, bail, ensure};
use connectrpc::client::{ClientConfig, HttpClient};
use connectrpc::{Protocol, rustls};
use http::{HeaderMap, HeaderValue, Uri, header};
use std::sync::Arc;
use trogon_std::post_quantum_preferred_provider;

pub type BoardClient = trogonai::board::v1alpha1::BoardServiceClient<HttpClient>;

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase())
}

pub fn new_board_id() -> String {
    new_id("brd")
}

pub fn new_tenant_definition_id() -> String {
    new_id("def")
}

pub fn new_tenant_option_id() -> String {
    new_id("opt")
}

pub fn new_thread_id() -> String {
    new_id("thr")
}

pub fn new_task_id() -> String {
    new_id("tsk")
}

pub fn new_message_id() -> String {
    new_id("msg")
}

pub fn new_schedule_id() -> String {
    new_id("sch")
}

/// Connect with the host trust store. The server verifies the bearer and any requested profile.
pub fn connect(endpoint: &str, protocol: Protocol, token: Option<&str>, profile: Option<&str>) -> Result<BoardClient> {
    let uri = endpoint.parse::<Uri>().context("invalid Board endpoint")?;
    ensure!(uri.authority().is_some(), "Board endpoint needs a host");
    if token.is_some() && uri.scheme_str() == Some("http") {
        let host = uri
            .host()
            .unwrap_or_default()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback());
        ensure!(loopback, "remote bearer authentication requires HTTPS");
    }
    let transport = match uri.scheme_str() {
        Some("https") => {
            let mut roots = rustls::RootCertStore::empty();
            for certificate in rustls_native_certs::load_native_certs().certs {
                roots.add(certificate)?;
            }
            ensure!(!roots.is_empty(), "host certificate store is empty");
            let tls = rustls::ClientConfig::builder_with_provider(Arc::new(post_quantum_preferred_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
            HttpClient::with_tls(Arc::new(tls))
        }
        Some("http") if protocol == Protocol::Grpc => HttpClient::plaintext_http2_only(),
        Some("http") => HttpClient::plaintext(),
        _ => bail!("Board endpoint needs an HTTP or HTTPS scheme"),
    };
    let mut headers = HeaderMap::new();
    if let Some(token) = token {
        ensure!(!token.is_empty(), "empty Board token");
        let mut value =
            HeaderValue::from_str(&format!("Bearer {token}")).context("invalid Board authorization metadata")?;
        value.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, value);
    }
    if let Some(profile) = profile {
        headers.insert(
            "board-profile",
            HeaderValue::from_str(profile).context("invalid profile metadata")?,
        );
    }
    let config = ClientConfig::new(uri)
        .with_protocol(protocol)
        .with_default_headers(headers);
    Ok(BoardClient::new(transport, config))
}

/// Exchange the parent credential for a profile-scoped client with an explicit permission cap.
pub async fn as_handle(
    parent: &BoardClient,
    board_id: &str,
    profile: &str,
    can: &[trogonai::board::v1alpha1::Permission],
    ttl_seconds: u32,
) -> Result<BoardClient> {
    let request = trogonai::board::v1alpha1::NarrowHandleRequest {
        board_id: board_id.into(),
        profile: profile.into(),
        can: can.iter().copied().map(Into::into).collect(),
        ttl_seconds,
        ..Default::default()
    };
    let credential = parent.narrow_handle(request).await?.into_owned();
    ensure!(
        !credential.access_token.is_empty(),
        "gateway returned an empty delegated credential"
    );
    connect(
        &parent.config().base_uri().to_string(),
        parent.config().protocol(),
        Some(&credential.access_token),
        None,
    )
}

/// Parse `KEY=VALUE` labels, refusing empty or repeated keys.
pub fn label_map(labels: &[String]) -> Result<std::collections::BTreeMap<String, String>> {
    let mut result = std::collections::BTreeMap::new();
    for label in labels {
        let (k, v) = label.split_once('=').context("label must be KEY=VALUE")?;
        ensure!(
            !k.is_empty() && result.insert(k.to_owned(), v.to_owned()).is_none(),
            "label key is empty or repeated"
        );
    }
    Ok(result)
}
