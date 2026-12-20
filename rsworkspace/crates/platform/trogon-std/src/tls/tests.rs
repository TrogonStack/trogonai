use std::sync::Arc;

use super::install_default_crypto_provider;
use super::test_support::KeyExchangeRecorder;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore};

#[test]
fn installs_a_process_wide_provider() {
    install_default_crypto_provider();

    assert!(CryptoProvider::get_default().is_some());
}

#[test]
fn installing_again_keeps_the_installed_provider() {
    install_default_crypto_provider();
    let installed = CryptoProvider::get_default().map(Arc::as_ptr);

    install_default_crypto_provider();

    assert_eq!(CryptoProvider::get_default().map(Arc::as_ptr), installed);
}

#[test]
fn a_client_on_the_installed_provider_negotiates_post_quantum_key_exchange() {
    install_default_crypto_provider();
    let server = KeyExchangeRecorder::start();
    let config = ClientConfig::builder()
        .with_root_certificates(RootCertStore::empty())
        .with_no_client_auth();
    let mut client = ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap()).unwrap();
    let mut socket = std::net::TcpStream::connect(server.address()).unwrap();

    let _ = client.complete_io(&mut socket);

    assert_eq!(server.next_group(), Some(NamedGroup::X25519MLKEM768));
}
