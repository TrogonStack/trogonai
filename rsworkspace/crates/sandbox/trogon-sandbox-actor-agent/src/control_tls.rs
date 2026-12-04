use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum_server::tls_rustls::RustlsConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum ControlTlsError {
    #[error("cannot read control TLS material")]
    Pem(#[from] rustls::pki_types::pem::Error),
    #[error("invalid control TLS certificate or private key")]
    Identity(#[from] rustls::Error),
    #[error("invalid control TLS client trust anchors")]
    Trust(#[from] rustls::server::VerifierBuilderError),
    #[error("control TLS listener failed")]
    Listener(#[from] std::io::Error),
}

/// The client CA must belong to the lease. Every client it signs can operate the guest.
pub fn control_tls_config(directory: &Path) -> Result<RustlsConfig, ControlTlsError> {
    trogon_std::tls::install_default_crypto_provider();
    let mut clients = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(directory.join("worker-ca.pem"))? {
        clients.add(cert?)?;
    }
    let certs = CertificateDer::pem_file_iter(directory.join("guest.pem"))?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(directory.join("guest.key"))?;
    tls_server(clients, certs, key)
}

pub fn control_disk_tls(source: impl std::io::Read) -> Result<RustlsConfig, ControlTlsError> {
    trogon_std::tls::install_default_crypto_provider();
    let record = crate::ControlDisk::read_from(source)?;
    let mut clients = RootCertStore::empty();
    clients.add(CertificateDer::from(record.worker_ca))?;
    tls_server(
        clients,
        vec![CertificateDer::from(record.guest_cert)],
        rustls::pki_types::PrivatePkcs8KeyDer::from(record.guest_pkcs8).into(),
    )
}

fn tls_server(
    clients: RootCertStore,
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<RustlsConfig, ControlTlsError> {
    let verifier = WebPkiClientVerifier::builder(Arc::new(clients)).build()?;
    let mut config = ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(RustlsConfig::from_config(Arc::new(config)))
}

pub async fn serve_control_tls(
    listener: TcpListener,
    app: Router,
    tls: RustlsConfig,
    cancel: CancellationToken,
) -> Result<(), ControlTlsError> {
    crate::serve::connections(
        listener,
        app,
        Some(tokio_rustls::TlsAcceptor::from(tls.get_inner())),
        cancel,
    )
    .await;
    Ok(())
}
