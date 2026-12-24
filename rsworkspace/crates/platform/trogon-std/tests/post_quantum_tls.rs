#![cfg(feature = "tls")]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "test assertions may fail loudly"
)]

use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};
use trogon_std::post_quantum_preferred_provider;

const TIMEOUT: Duration = Duration::from_secs(10);

fn server_config(certificate: CertificateDer<'static>, key: Vec<u8>) -> io::Result<ServerConfig> {
    ServerConfig::builder_with_provider(Arc::new(post_quantum_preferred_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)))
        .map_err(io::Error::other)
}

fn client_config(certificate: CertificateDer<'static>) -> io::Result<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(certificate).map_err(io::Error::other)?;
    Ok(
        ClientConfig::builder_with_provider(Arc::new(post_quantum_preferred_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn serve_one(listener: TcpListener, config: ServerConfig) -> io::Result<()> {
    let (mut socket, _) = listener.accept()?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    let mut connection = ServerConnection::new(Arc::new(config)).map_err(io::Error::other)?;
    while connection.is_handshaking() {
        connection.complete_io(&mut socket)?;
    }
    Ok(())
}

#[test]
fn tls13_client_negotiates_x25519_mlkem768() -> io::Result<()> {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).map_err(io::Error::other)?;
    let certificate = cert.der().clone();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server_certificate = certificate.clone();
    let server = thread::spawn(move || {
        serve_one(
            listener,
            server_config(server_certificate, signing_key.serialize_der())?,
        )
    });

    let mut socket = TcpStream::connect(address)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    let server_name = ServerName::try_from("localhost").map_err(io::Error::other)?;
    let mut connection =
        ClientConnection::new(Arc::new(client_config(certificate)?), server_name).map_err(io::Error::other)?;
    while connection.is_handshaking() {
        connection.complete_io(&mut socket)?;
    }

    assert_eq!(
        connection.negotiated_key_exchange_group().map(|group| group.name()),
        Some(rustls::NamedGroup::X25519MLKEM768)
    );
    server.join().map_err(|_| io::Error::other("server thread panicked"))?
}
