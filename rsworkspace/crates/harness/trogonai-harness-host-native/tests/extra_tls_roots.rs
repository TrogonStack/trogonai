//! Extra CA roots: trusted alongside the bundled public roots, never instead of
//! them, and a bad file is an error that names it.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/tls_peer.rs"]
mod tls_peer;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_executor::block_on;
use futures_util::StreamExt;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use trogon_std::tls::test_support::KeyExchangeRecorder;
use trogonai_harness_host::{HttpRequest, HttpTransport};
use trogonai_harness_host_native::http::{AdmittedTlsRoots, NativeHttpTransport};
use trogonai_harness_host_native::http_pool::HttpPool;
use trogonai_harness_host_native::tls_roots::{ExtraTlsRoots, ExtraTlsRootsError};

const WAIT: Duration = Duration::from_secs(5);

fn source() -> PathBuf {
    PathBuf::from("/etc/example/extra-ca.pem")
}

/// Sends one GET and returns the status and the whole body.
fn get(transport: &NativeHttpTransport, url: &str) -> Result<(u16, Vec<u8>), String> {
    block_on(async {
        let response = transport
            .send(HttpRequest::get(url.to_owned()))
            .await
            .map_err(|error| format!("{error:?}"))?;
        let status = response.status;
        let mut body = Vec::new();
        let mut stream = response.body;
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk.map_err(|error| format!("{error:?}"))?);
        }
        Ok((status, body))
    })
}

fn assert_names(error: &ExtraTlsRootsError, path: &Path) {
    let named = match error {
        ExtraTlsRootsError::Unreadable { path, .. }
        | ExtraTlsRootsError::MalformedPem { path }
        | ExtraTlsRootsError::NoCertificates { path }
        | ExtraTlsRootsError::InvalidCertificate { path, .. }
        | ExtraTlsRootsError::NotACertificateAuthority { path, .. }
        | ExtraTlsRootsError::TooManyCertificates { path, .. }
        | ExtraTlsRootsError::TooLarge { path, .. } => path,
    };
    assert_eq!(named, path, "error does not name the file");
}

#[test]
fn a_peer_signed_by_an_unknown_ca_is_refused_with_bundled_roots_only() {
    let peer = tls_peer::start("unknown-ca");
    let refused = get(&NativeHttpTransport::with_timeout(WAIT), &peer.url);
    assert!(refused.is_err(), "bundled roots accepted a private CA");
    assert_eq!(peer.answered.load(Ordering::SeqCst), 0);
}

#[test]
fn extra_roots_admit_a_peer_signed_by_the_named_ca() {
    let peer = tls_peer::start("named-ca");
    let roots = ExtraTlsRoots::from_pem(&source(), peer.ca_pem.as_bytes()).unwrap();
    let transport = NativeHttpTransport::with_timeout(WAIT).with_extra_roots(&roots);
    assert_eq!(get(&transport, &peer.url), Ok((200, tls_peer::BODY.to_vec())));
}

#[test]
fn extra_roots_for_another_ca_still_refuse_the_peer() {
    let peer = tls_peer::start("peer-ca");
    let unrelated = tls_peer::start("unrelated-ca");
    let roots = ExtraTlsRoots::from_pem(&source(), unrelated.ca_pem.as_bytes()).unwrap();
    let transport = NativeHttpTransport::with_timeout(WAIT).with_extra_roots(&roots);
    assert!(get(&transport, &peer.url).is_err());
    assert_eq!(peer.answered.load(Ordering::SeqCst), 0);
}

#[test]
fn extra_roots_keep_the_bundled_public_roots() {
    let peer = tls_peer::start("additive-ca");
    let roots = ExtraTlsRoots::from_pem(&source(), peer.ca_pem.as_bytes()).unwrap();
    assert_eq!(roots.len(), 1);
    assert!(ExtraTlsRoots::bundled_root_count() > 100);
    assert_eq!(roots.trusted_root_count(), ExtraTlsRoots::bundled_root_count() + 1);
}

#[test]
fn a_pooled_transport_honours_extra_roots() {
    let peer = tls_peer::start("pooled-ca");
    let roots = ExtraTlsRoots::from_pem(&source(), peer.ca_pem.as_bytes()).unwrap();
    let pool = Arc::new(HttpPool::with_extra_roots(&roots));
    let transport = NativeHttpTransport::pooled_with_timeout(Arc::clone(&pool), WAIT);
    assert_eq!(get(&transport, &peer.url), Ok((200, tls_peer::BODY.to_vec())));
    let default_pool = Arc::new(HttpPool::new());
    let refused = NativeHttpTransport::pooled_with_timeout(default_pool, WAIT);
    assert!(get(&refused, &peer.url).is_err());
}

#[test]
fn a_bundle_of_several_certificates_is_read_in_full() {
    let first = tls_peer::start("bundle-ca-one");
    let second = tls_peer::start("bundle-ca-two");
    let bundle = format!("# comment lines are allowed\n{}{}", first.ca_pem, second.ca_pem);
    let roots = ExtraTlsRoots::from_pem(&source(), bundle.as_bytes()).unwrap();
    assert_eq!(roots.len(), 2);
    let transport = NativeHttpTransport::with_timeout(WAIT).with_extra_roots(&roots);
    assert!(get(&transport, &first.url).is_ok());
    assert!(get(&transport, &second.url).is_ok());
}

#[test]
fn malformed_pem_is_refused_with_an_error_naming_the_file() {
    let pem = b"-----BEGIN CERTIFICATE-----\n!!!! not base64 !!!!\n-----END CERTIFICATE-----\n";
    let error = ExtraTlsRoots::from_pem(&source(), pem).unwrap_err();
    assert_eq!(error, ExtraTlsRootsError::MalformedPem { path: source() });
    assert_names(&error, &source());
}

#[test]
fn a_file_without_certificates_is_refused_with_an_error_naming_the_file() {
    for pem in [&b""[..], b"just some text\n"] {
        let error = ExtraTlsRoots::from_pem(&source(), pem).unwrap_err();
        assert_eq!(error, ExtraTlsRootsError::NoCertificates { path: source() });
        assert_names(&error, &source());
    }
}

#[test]
fn a_certificate_block_that_is_not_a_certificate_is_refused_by_position() {
    let peer = tls_peer::start("good-ca");
    // Valid base64 armour around bytes that are not DER.
    let garbage = "-----BEGIN CERTIFICATE-----\nAAECAwQFBgcICQ==\n-----END CERTIFICATE-----\n";
    let pem = format!("{}{garbage}", peer.ca_pem);
    let error = ExtraTlsRoots::from_pem(&source(), pem.as_bytes()).unwrap_err();
    assert_eq!(
        error,
        ExtraTlsRootsError::InvalidCertificate {
            path: source(),
            index: 1
        }
    );
    assert_names(&error, &source());
    assert_eq!(
        error.to_string(),
        "extra CA file /etc/example/extra-ca.pem: certificate 2 is not a valid X.509 certificate"
    );
}

#[test]
fn a_server_certificate_is_refused_as_an_extra_root() {
    let peer = tls_peer::start("leaf-ca");
    let pem = format!("{}{}", peer.ca_pem, peer.leaf_pem);
    let error = ExtraTlsRoots::from_pem(&source(), pem.as_bytes()).unwrap_err();
    assert_eq!(
        error,
        ExtraTlsRootsError::NotACertificateAuthority {
            path: source(),
            index: 1
        }
    );
    assert_names(&error, &source());
    assert_eq!(
        error.to_string(),
        "extra CA file /etc/example/extra-ca.pem: certificate 2 is not a CA certificate (basicConstraints CA:TRUE is missing)"
    );
}

#[test]
fn a_missing_file_is_refused_with_an_error_naming_the_file() {
    let path = PathBuf::from("/nonexistent/trogonai-extra-ca-test/ca.pem");
    let error = ExtraTlsRoots::from_file(&path).unwrap_err();
    assert_eq!(
        error,
        ExtraTlsRootsError::Unreadable {
            path: path.clone(),
            kind: std::io::ErrorKind::NotFound
        }
    );
    assert_names(&error, &path);
}

#[test]
fn every_client_negotiates_post_quantum_key_exchange() {
    let server = KeyExchangeRecorder::start();
    let url = format!("https://localhost:{}/", server.address().port());
    let ca_pem = tls_peer::start("unrelated-ca").ca_pem;
    let roots = ExtraTlsRoots::from_pem(&source(), ca_pem.as_bytes()).unwrap();
    let admitted = AdmittedTlsRoots::admitted(vec![
        CertificateDer::from_pem_slice(ca_pem.as_bytes()).unwrap().to_vec(),
    ]);
    let clients = [
        ("bundled roots", NativeHttpTransport::with_timeout(WAIT)),
        (
            "extra roots",
            NativeHttpTransport::with_timeout(WAIT).with_extra_roots(&roots),
        ),
        (
            "admitted roots",
            NativeHttpTransport::with_admitted_roots(WAIT, admitted).unwrap(),
        ),
        ("pool", NativeHttpTransport::with_pool(Arc::new(HttpPool::new()))),
        (
            "pool with extra roots",
            NativeHttpTransport::with_pool(Arc::new(HttpPool::with_extra_roots(&roots))),
        ),
    ];
    for (name, client) in clients {
        assert!(get(&client, &url).is_err(), "{name} trusted a self-signed server");
        assert_eq!(server.next_group(), Some(rustls::NamedGroup::X25519MLKEM768), "{name}");
    }
}
