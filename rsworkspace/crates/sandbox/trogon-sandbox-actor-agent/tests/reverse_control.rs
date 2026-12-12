#![cfg(feature = "server")]

use std::error::Error;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum_server::tls_rustls::RustlsConfig;
use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyUsagePurpose};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_actor_agent::{
    ActorIdentitySource, AgentState, BIND_PATH, ControlDisk, ControlTlsError, GUEST_PROTOCOL_VERSION, READYZ_PATH,
    WORKER_PROTOCOL_VERSION_HEADER, bootstrap_tls, control_router, serve_reverse_control,
};
use trogon_workload_identity::test_support::{TestCa, TestIdentity};

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;
const BOUND: Duration = Duration::from_secs(3);

struct OwnedTask<T>(JoinHandle<T>);

impl<T: Send + 'static> OwnedTask<T> {
    fn spawn(future: impl Future<Output = T> + Send + 'static) -> Self {
        Self(tokio::spawn(future))
    }

    async fn finish(&mut self) -> TestResult<T> {
        Ok(tokio::time::timeout(BOUND, &mut self.0).await??)
    }
}

impl<T> Drop for OwnedTask<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn identity(ca: &TestCa, name: &str, usage: ExtendedKeyUsagePurpose) -> TestResult<TestIdentity> {
    let mut params = CertificateParams::new(vec!["127.0.0.1".into()])?;
    params.extended_key_usages = vec![usage];
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    Ok(ca.issue_with_params(name, params))
}

fn sector(ca: &TestCa) -> TestResult<Vec<u8>> {
    let guest = identity(ca, "guest", ExtendedKeyUsagePurpose::ServerAuth)?;
    let key = guest.private_key();
    let record = ControlDisk {
        worker_ca: ca.root().to_vec(),
        guest_cert: guest.certificates()[0].to_vec(),
        guest_pkcs8: key.secret_der().to_vec(),
    };
    let mut bytes = Vec::new();
    record.write_to(&mut bytes)?;
    assert_eq!(bytes.len(), 64 * 1024);
    Ok(bytes)
}

async fn bootstrap(bytes: Vec<u8>, hold_open: bool) -> TestResult<Result<RustlsConfig, ControlTlsError>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let mut server = OwnedTask::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        socket.write_all(&bytes).await?;
        if hold_open {
            stopped.cancelled().await;
        }
        Ok::<_, io::Error>(())
    });
    let result = tokio::time::timeout(BOUND, bootstrap_tls(address)).await;
    stop.cancel();
    server.finish().await??;
    Ok(result?)
}

#[tokio::test]
async fn bootstrap_reads_one_fixed_sector_without_waiting_for_eof() -> TestResult {
    bootstrap(sector(&TestCa::new())?, true).await??;
    Ok(())
}

#[tokio::test]
async fn bootstrap_rejects_truncated_and_invalid_sectors() -> TestResult {
    let mut truncated = sector(&TestCa::new())?;
    truncated.truncate(ControlDisk::SIZE - 1);
    assert!(
        matches!(bootstrap(truncated, false).await?, Err(ControlTlsError::Listener(error))
        if error.kind() == io::ErrorKind::UnexpectedEof)
    );
    assert!(
        matches!(bootstrap(vec![0; ControlDisk::SIZE], false).await?, Err(ControlTlsError::Listener(error))
        if error.kind() == io::ErrorKind::InvalidData)
    );
    let mut oversized_field = sector(&TestCa::new())?;
    oversized_field[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(
        matches!(bootstrap(oversized_field, false).await?, Err(ControlTlsError::Listener(error))
        if error.kind() == io::ErrorKind::InvalidData)
    );
    Ok(())
}

fn connector(ca: &TestCa, worker: TestIdentity) -> TestResult<TlsConnector> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.root())?;
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_client_auth_cert(worker.certificates(), worker.private_key())?;
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn request(listener: &TcpListener, connector: &TlsConnector, request: &[u8]) -> TestResult<Vec<u8>> {
    tokio::time::timeout(BOUND, async {
        let (socket, _) = listener.accept().await?;
        let name = ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
        let mut stream = connector.connect(name, socket).await?;
        stream.write_all(request).await?;
        let mut response = Vec::new();
        stream.take(8193).read_to_end(&mut response).await?;
        assert!(response.len() <= 8192);
        Ok(response)
    })
    .await?
}

fn http_request(method: &str, path: &str, body: &str) -> Vec<u8> {
    format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n{WORKER_PROTOCOL_VERSION_HEADER}: {GUEST_PROTOCOL_VERSION}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

#[tokio::test]
async fn reverse_control_authenticates_workers_and_serves_readiness_and_bind() -> TestResult {
    tokio::time::timeout(Duration::from_secs(15), async {
        let ca = TestCa::new();
        let tls = bootstrap(sector(&ca)?, true).await??;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address: SocketAddr = listener.local_addr()?;
        let state = Arc::new(AgentState::new(ActorIdentitySource::default()));
        let stop = CancellationToken::new();
        let mut server = OwnedTask::spawn(serve_reverse_control(address, control_router(state), tls, stop.clone()));
        let wrong_ca = TestCa::new();
        let wrong = connector(
            &ca,
            identity(&wrong_ca, "foreign-worker", ExtendedKeyUsagePurpose::ClientAuth)?,
        )?;
        let ready = http_request("GET", READYZ_PATH, "");
        if let Ok(response) = request(&listener, &wrong, &ready).await {
            assert!(
                !response.starts_with(b"HTTP/1.1 200"),
                "untrusted worker reached readiness"
            );
        }
        let trusted = connector(&ca, identity(&ca, "worker", ExtendedKeyUsagePurpose::ClientAuth)?)?;
        assert!(request(&listener, &trusted, &ready).await?.starts_with(b"HTTP/1.1 200"));
        let bind = http_request("POST", BIND_PATH, r#"{"lease_id":"reverse-control-proof"}"#);
        assert!(request(&listener, &trusted, &bind).await?.starts_with(b"HTTP/1.1 204"));
        stop.cancel();
        server.finish().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    })
    .await?
}
