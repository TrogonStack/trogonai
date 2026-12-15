//! A loopback HTTPS peer whose certificate chains to a CA generated per test.
//!
//! No public root signs the CA, so a client that trusts only the bundled roots
//! must refuse the peer, and one that also trusts the CA must accept it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

/// The body every successful request receives.
pub const BODY: &[u8] = b"verified peer";

/// A running peer and the CA that signed it.
pub struct TlsPeer {
    /// `https://127.0.0.1:<port>/`.
    pub url: String,
    /// The signing CA, PEM-encoded, as a person would put it in a file.
    pub ca_pem: String,
    /// The peer's own (non-CA) certificate, PEM-encoded.
    #[allow(
        dead_code,
        reason = "this module is shared by test binaries and only some read the leaf"
    )]
    pub leaf_pem: String,
    /// How many requests completed a handshake and were answered.
    pub answered: Arc<AtomicUsize>,
}

/// Starts a peer on an ephemeral loopback port.
///
/// The listener thread is detached: it serves until the test process exits.
pub fn start(issuer_name: &str) -> TlsPeer {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, issuer_name);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::CrlSign,
    ];
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let leaf_params = CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()]).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &ca).unwrap();
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(leaf.der().to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}/", listener.local_addr().unwrap());
    let answered = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&answered);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let config = Arc::clone(&config);
            let counter = Arc::clone(&counter);
            thread::spawn(move || {
                let Ok(connection) = ServerConnection::new(config) else {
                    return;
                };
                let mut tls = StreamOwned::new(connection, stream);
                // A handshake the client refuses surfaces here as a read error,
                // and the request is never answered.
                let mut head = Vec::new();
                let mut byte = [0_u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match tls.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    BODY.len()
                );
                // Counted before the bytes leave: the client can read the response and
                // check the count while this thread is still between the flush and an
                // increment placed after it.
                counter.fetch_add(1, Ordering::SeqCst);
                if tls.write_all(response.as_bytes()).is_err() || tls.write_all(BODY).is_err() || tls.flush().is_err() {
                    counter.fetch_sub(1, Ordering::SeqCst);
                }
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    TlsPeer {
        url,
        ca_pem: ca.pem(),
        leaf_pem: leaf.pem(),
        answered,
    }
}
