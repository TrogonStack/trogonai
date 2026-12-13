//! External consumer of the native host-admitted TLS-root seam.
//! Constructor support and matched wire verification are separate contracts.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "test support reads the variables the test runner and the developer set to locate artifacts and to opt out; there is no injected environment in a test binary"
    )
)]

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::Full;
use hyper::service::service_fn;
use hyper::{Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{RootCertStore, ServerConfig};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpTransport};
use trogonai_harness_host_native::http::{AdmittedTlsRoots, NativeHttpTransport};
use trogonai_harness_types::SecretBytes;

fn tls_material(include_ip_san: bool, issuer_name: &str) -> (Arc<ServerConfig>, Vec<u8>, CertificateDer<'static>) {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, issuer_name);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::CrlSign,
    ];
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let mut names = vec!["localhost".to_owned()];
    if include_ip_san {
        names.push("127.0.0.1".to_owned());
    }
    let leaf_params = CertificateParams::new(names).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &ca).unwrap();
    let private = SecretBytes::new(leaf_key.serialize_der());
    let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivatePkcs8KeyDer::from(private.expose().to_vec()).into(),
        )
        .unwrap();
    (Arc::new(config), ca.der().as_ref().to_vec(), leaf.der().clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeFailure {
    Transport,
    Timeout,
    StreamStalled,
    Cancelled,
    InvalidRequest,
}

fn native_failure(error: HttpError) -> NativeFailure {
    match error {
        HttpError::Transport { .. } => NativeFailure::Transport,
        HttpError::Timeout => NativeFailure::Timeout,
        HttpError::StreamStalled => NativeFailure::StreamStalled,
        HttpError::Cancelled => NativeFailure::Cancelled,
        HttpError::InvalidRequest(_) => NativeFailure::InvalidRequest,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientFailure {
    BeforeHead(NativeFailure),
    Body(NativeFailure),
    BodyLimit,
    AttemptDeadline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerTlsRefusal {
    UnknownCaAlert,
    BadCertificateAlert,
    Other,
}

fn peer_tls_refusal(error: &io::Error) -> PeerTlsRefusal {
    match error.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::AlertReceived(rustls::AlertDescription::UnknownCA)) => PeerTlsRefusal::UnknownCaAlert,
        Some(rustls::Error::AlertReceived(rustls::AlertDescription::BadCertificate)) => {
            PeerTlsRefusal::BadCertificateAlert
        }
        _ => PeerTlsRefusal::Other,
    }
}

fn rustls_failure_variant(error: &rustls::Error) -> (&'static str, Option<u8>) {
    match error {
        rustls::Error::InappropriateMessage { .. } => ("InappropriateMessage", None),
        rustls::Error::InappropriateHandshakeMessage { .. } => ("InappropriateHandshakeMessage", None),
        rustls::Error::InvalidEncryptedClientHello(_) => ("InvalidEncryptedClientHello", None),
        rustls::Error::InvalidMessage(_) => ("InvalidMessage", None),
        rustls::Error::NoCertificatesPresented => ("NoCertificatesPresented", None),
        rustls::Error::UnsupportedNameType => ("UnsupportedNameType", None),
        rustls::Error::DecryptError => ("DecryptError", None),
        rustls::Error::EncryptError => ("EncryptError", None),
        rustls::Error::PeerIncompatible(_) => ("PeerIncompatible", None),
        rustls::Error::PeerMisbehaved(_) => ("PeerMisbehaved", None),
        rustls::Error::AlertReceived(alert) => ("AlertReceived", Some(u8::from(*alert))),
        rustls::Error::InvalidCertificate(_) => ("InvalidCertificate", None),
        rustls::Error::InvalidCertRevocationList(_) => ("InvalidCertRevocationList", None),
        rustls::Error::General(_) => ("General", None),
        rustls::Error::FailedToGetCurrentTime => ("FailedToGetCurrentTime", None),
        rustls::Error::FailedToGetRandomBytes => ("FailedToGetRandomBytes", None),
        rustls::Error::HandshakeNotComplete => ("HandshakeNotComplete", None),
        rustls::Error::PeerSentOversizedRecord => ("PeerSentOversizedRecord", None),
        rustls::Error::NoApplicationProtocol => ("NoApplicationProtocol", None),
        rustls::Error::BadMaxFragmentSize => ("BadMaxFragmentSize", None),
        rustls::Error::InconsistentKeys(_) => ("InconsistentKeys", None),
        rustls::Error::Other(_) => ("Other", None),
        _ => ("UnknownRustlsVariant", None),
    }
}

fn report_peer_tls_failure(error: &io::Error) {
    let direct_rustls = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some();
    let mut source: Option<&(dyn std::error::Error + 'static)> =
        error.get_ref().map(|inner| inner as &(dyn std::error::Error + 'static));
    let mut causes = Vec::new();
    for depth in 0..8 {
        let Some(inner) = source else { break };
        let typed = inner.downcast_ref::<rustls::Error>().map(rustls_failure_variant);
        let io = inner.downcast_ref::<io::Error>();
        causes.push(serde_json::json!({
            "depth": depth,
            "rustls_variant": typed.map(|(variant, _)| variant),
            "alert_code": typed.and_then(|(_, alert)| alert),
            "io_error_kind": io.map(|error| format!("{:?}", error.kind())),
            "raw_os_error": io.and_then(io::Error::raw_os_error),
        }));
        source = inner.source();
    }
    eprintln!(
        "PEER_TLS_FAILURE_DIAGNOSTIC {}",
        serde_json::json!({
            "io_error_kind": format!("{:?}", error.kind()),
            "raw_os_error": error.raw_os_error(),
            "inner_downcasts_to_rustls_error": direct_rustls,
            "causes": causes,
            "source_chain_truncated": source.is_some(),
        })
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FixtureVerification {
    Valid,
    UnknownIssuer,
    NotValidForName,
    Other,
}

fn fixture_verification(leaf: &CertificateDer<'_>, root: &[u8], name: &str) -> FixtureVerification {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(root.to_vec()))
        .expect("fixture root encoding");
    let verifier = WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
    )
    .build()
    .expect("normal fixture certificate verifier");
    let name = ServerName::try_from(name.to_owned()).expect("fixture verification name");
    match verifier.verify_server_cert(leaf, &[], &name, &[], UnixTime::now()) {
        Ok(_) => FixtureVerification::Valid,
        Err(rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)) => {
            FixtureVerification::UnknownIssuer
        }
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::NotValidForName | rustls::CertificateError::NotValidForNameContext { .. },
        )) => FixtureVerification::NotValidForName,
        Err(_) => FixtureVerification::Other,
    }
}

struct Observation {
    client: Result<(u16, Vec<u8>), ClientFailure>,
    accepted_connections: usize,
    http_requests: usize,
    peer_tls_accepted: bool,
    peer_tls_refusal: Option<PeerTlsRefusal>,
}

async fn attempt(config: Arc<ServerConfig>, transport: NativeHttpTransport, server_name: &str) -> Observation {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let server_accepted = accepted.clone();
    let server_requests = requests.clone();
    let mut server = tokio::spawn(async move {
        let (socket, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .map_err(|_| io::Error::other("accept deadline"))??;
        drop(listener);
        server_accepted.fetch_add(1, Ordering::SeqCst);
        let handshake = tokio::time::timeout(Duration::from_secs(2), TlsAcceptor::from(config).accept(socket))
            .await
            .map_err(|_| io::Error::other("handshake deadline"))?;
        let tls = match handshake {
            Ok(tls) => tls,
            Err(error) => {
                report_peer_tls_failure(&error);
                return Ok::<_, io::Error>(Some(peer_tls_refusal(&error)));
            }
        };
        let service = service_fn(move |_request| {
            server_requests.fetch_add(1, Ordering::SeqCst);
            async {
                Ok::<_, Infallible>(
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("connection", "close")
                        .body(Full::new(Bytes::from_static(b"verified peer")))
                        .unwrap(),
                )
            }
        });
        hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .max_buf_size(32 * 1024)
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(2))
            .serve_connection(TokioIo::new(tls), service)
            .await
            .map_err(|_| io::Error::other("fixture HTTP failure"))?;
        Ok(None)
    });
    let request = HttpRequest::get(format!("https://{server_name}:{}/proof", address.port())).unredirected();
    let send = async {
        let mut response = transport
            .send(request)
            .await
            .map_err(|error| ClientFailure::BeforeHead(native_failure(error)))?;
        let mut body = Vec::new();
        while let Some(chunk) = response.body.next().await {
            let chunk = chunk.map_err(|error| ClientFailure::Body(native_failure(error)))?;
            if chunk.len() > 32_usize.saturating_sub(body.len()) {
                return Err(ClientFailure::BodyLimit);
            }
            body.extend_from_slice(&chunk);
        }
        Ok((response.status, body))
    };
    let client = tokio::time::timeout(Duration::from_secs(3), send)
        .await
        .unwrap_or(Err(ClientFailure::AttemptDeadline));
    let joined = tokio::time::timeout(Duration::from_secs(2), &mut server).await;
    let forced_cleanup = joined.is_err();
    if forced_cleanup {
        server.abort();
        let _ = server.await;
    }
    assert!(
        !forced_cleanup,
        "peer task did not drain independently of client deadline"
    );
    let peer_tls_refusal = joined.unwrap().expect("peer task panicked").expect("peer setup failed");
    let peer_tls_accepted = peer_tls_refusal.is_none();
    Observation {
        client,
        accepted_connections: accepted.load(Ordering::SeqCst),
        http_requests: requests.load(Ordering::SeqCst),
        peer_tls_accepted,
        peer_tls_refusal,
    }
}

#[path = "support/direct_environment.rs"]
mod direct_environment;

fn require_direct_fixture_environment() {
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        assert!(
            std::env::var_os(name).is_none(),
            "fixture child must remove proxy variable by name: {name}"
        );
    }
}

fn admitted_transport(root: Vec<u8>) -> NativeHttpTransport {
    match NativeHttpTransport::with_admitted_roots(Duration::from_secs(1), AdmittedTlsRoots::admitted(vec![root])) {
        Ok(transport) => transport,
        Err(_) => panic!("public native transport refused a valid admitted fixture root"),
    }
}

fn require_tls_acceptance(observed: &Observation) {
    assert_eq!(observed.accepted_connections, 1);
    assert!(observed.peer_tls_accepted);
    assert!(observed.peer_tls_refusal.is_none());
    assert_eq!(observed.http_requests, 1);
    assert_eq!(observed.client, Ok((200, b"verified peer".to_vec())));
}

fn require_tls_refusal(observed: &Observation) {
    assert_eq!(
        observed.accepted_connections, 1,
        "negative control must reach the same configured TLS peer"
    );
    assert!(observed.client.is_err());
    assert!(!observed.peer_tls_accepted);
    assert!(observed.peer_tls_refusal.is_some());
    assert_eq!(observed.http_requests, 0);
    assert_eq!(
        observed.client,
        Err(ClientFailure::BeforeHead(NativeFailure::Transport))
    );
}

#[test]
fn valid_admitted_roots_construct_an_unpooled_native_transport() {
    let (_server, root, leaf) = tls_material(true, "constructor-fixture-root");
    assert_eq!(
        fixture_verification(&leaf, &root, "127.0.0.1"),
        FixtureVerification::Valid
    );
    let admitted =
        NativeHttpTransport::with_admitted_roots(Duration::from_secs(1), AdmittedTlsRoots::admitted(vec![root]));
    assert!(
        admitted.is_ok(),
        "public native transport cannot install a valid explicitly admitted root"
    );
    let admitted = admitted.ok().unwrap();
    assert!(!admitted.uses_pool());
    assert!(admitted.pool().is_none());
}

#[test]
fn admitted_roots_accept_the_same_peer_that_default_and_wrong_roots_refuse() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    require_direct_fixture_environment();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (server, root, leaf) = tls_material(true, "matched-trust-fixture-root");
            let (_unrelated_server, wrong_root, _unrelated_leaf) = tls_material(true, "unrelated-fixture-root");
            assert_eq!(
                fixture_verification(&leaf, &root, "127.0.0.1"),
                FixtureVerification::Valid
            );
            assert_eq!(
                fixture_verification(&leaf, &wrong_root, "127.0.0.1"),
                FixtureVerification::UnknownIssuer
            );

            let positive = attempt(server.clone(), admitted_transport(root.clone()), "127.0.0.1").await;
            require_tls_acceptance(&positive);
            let default_roots = attempt(
                server.clone(),
                NativeHttpTransport::with_timeout(Duration::from_secs(1)),
                "127.0.0.1",
            )
            .await;
            require_tls_refusal(&default_roots);
            let wrong_roots = attempt(server.clone(), admitted_transport(wrong_root), "127.0.0.1").await;
            require_tls_refusal(&wrong_roots);
            let positive_after_refusals = attempt(server, admitted_transport(root), "127.0.0.1").await;
            require_tls_acceptance(&positive_after_refusals);
        });
}

#[test]
fn admitted_root_preserves_hostname_verification_for_the_same_leaf_and_key() {
    if crate::direct_environment::delegated_to_direct_child() {
        return;
    }
    require_direct_fixture_environment();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (server, root, leaf) = tls_material(false, "matched-name-fixture-root");
            assert_eq!(
                fixture_verification(&leaf, &root, "localhost"),
                FixtureVerification::Valid
            );
            assert_eq!(
                fixture_verification(&leaf, &root, "127.0.0.1"),
                FixtureVerification::NotValidForName
            );

            let matching_name = attempt(server.clone(), admitted_transport(root.clone()), "localhost").await;
            require_tls_acceptance(&matching_name);
            let wrong_name = attempt(server.clone(), admitted_transport(root.clone()), "127.0.0.1").await;
            require_tls_refusal(&wrong_name);
            let matching_name_after_refusal = attempt(server, admitted_transport(root), "localhost").await;
            require_tls_acceptance(&matching_name_after_refusal);
        });
}

#[test]
fn empty_and_invalid_admitted_root_sets_are_refused_without_fallback() {
    let (_server, root, leaf) = tls_material(true, "root-validation-fixture-root");
    assert_eq!(
        fixture_verification(&leaf, &root, "127.0.0.1"),
        FixtureVerification::Valid
    );
    let invalid_der = vec![0x30, 0x80];
    assert!(
        RootCertStore::empty()
            .add(CertificateDer::from(invalid_der.clone()))
            .is_err()
    );
    for roots in [
        Vec::new(),
        vec![Vec::new()],
        vec![invalid_der.clone()],
        vec![root, invalid_der],
    ] {
        let refused =
            NativeHttpTransport::with_admitted_roots(Duration::from_secs(1), AdmittedTlsRoots::admitted(roots));
        assert!(
            refused.is_err(),
            "empty or invalid admitted roots must not fall back to other trust"
        );
    }
}
