use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use tokio_rustls::server::TlsStream;

use super::*;

pub(in crate::provider_connection) mod custody_tests;

const PROVIDER_HOST: &str = "provider.example";

#[tokio::test]
async fn rejects_untrusted_destinations_during_preflight() {
    let timeout = Duration::from_secs(1);
    for uri in [
        "http://provider.example/v1/responses",
        "https://@provider.example/v1/responses",
        "https://provider.example/v1/../responses",
        "/v1/responses",
    ] {
        let uri = uri.parse().unwrap();
        assert!(matches!(
            ProviderTransport::prepare(&uri, timeout).await,
            Err(ProviderTransportError::InvalidDestination)
        ));
    }
    for uri in [
        "https://127.0.0.1/v1/responses",
        "https://10.0.0.1/v1/responses",
        "https://[::ffff:127.0.0.1]/v1/responses",
    ] {
        let uri = uri.parse().unwrap();
        assert!(matches!(
            ProviderTransport::prepare(&uri, timeout).await,
            Err(ProviderTransportError::EgressDenied)
        ));
    }
}

#[test]
fn rejects_mixed_public_and_private_dns_answers() {
    let public = SocketAddr::from(([93, 184, 216, 34], 443));
    assert!(matches!(
        require_public_addresses(&[public, (Ipv4Addr::LOCALHOST, 443).into()]),
        Err(ProviderTransportError::EgressDenied)
    ));
    assert!(require_public_addresses(&[public]).is_ok());
}

#[tokio::test]
async fn sends_original_request_bytes_once_and_does_not_follow_redirects() {
    let (transport, listener, tls) = local_tls_transport().await;
    let uri = transport.approved_uri.clone();
    let body = b"{\"input\":\"fixture\"}";
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = tls.accept(socket).await.unwrap();
        let (headers, received_body) = read_request(&mut stream, body.len()).await;
        assert!(headers.starts_with(b"POST /v1/responses HTTP/1.1\r\n"));
        assert!(received_body.as_slice() == body);
        stream
            .write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
        listener
    });
    let request = Request::post(uri).body(body.to_vec()).unwrap();
    assert!(matches!(
        transport.send(test_authorized(request, Duration::from_secs(5))).await,
        Err(ProviderTransportError::RedirectDenied)
    ));
    let listener = server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn does_not_dispatch_when_the_hold_expires_during_tls_setup() {
    let (transport, listener, tls) = local_tls_transport().await;
    let uri = transport.approved_uri.clone();
    let hold = Duration::from_millis(400);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(hold + Duration::from_millis(100)).await;
        if let Ok(mut stream) = tls.accept(socket).await {
            let mut byte = [0];
            assert!(!matches!(stream.read(&mut byte).await, Ok(1)));
        }
    });
    let request = Request::post(uri).body(Vec::new()).unwrap();
    assert!(matches!(
        transport.send(test_authorized(request, hold)).await,
        Err(ProviderTransportError::AuthorizationExpired(_))
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn on_time_dispatch_can_receive_headers_and_data_after_the_hold() {
    let (transport, listener, tls) = local_tls_transport().await;
    let uri = transport.approved_uri.clone();
    let hold = Duration::from_millis(800);
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = tls.accept(socket).await.unwrap();
        let (_, body) = read_request(&mut stream, 2).await;
        assert_eq!(body, b"{}");
        tokio::time::sleep(hold + Duration::from_millis(100)).await;
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 5\r\nConnection: close\r\n\r\ndata\n").await.unwrap();
        stream.shutdown().await.unwrap();
    });

    let request = Request::post(uri).body(b"{}".to_vec()).unwrap();
    let mut response = transport.send(test_authorized(request, hold)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.chunk().await.unwrap().unwrap(), &b"data\n"[..]);
    assert!(response.chunk().await.unwrap().is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn withdrawn_guard_refuses_dispatch_before_connecting() {
    let (transport, listener, _tls) = local_tls_transport().await;
    let request = Request::post(transport.approved_uri.clone()).body(Vec::new()).unwrap();
    let authorized = test_authorized(request, Duration::from_secs(5));
    assert!(matches!(
        transport.send_guarded(authorized, Arc::new(|| false)).await,
        Err(ProviderTransportError::AuthorizationExpired(_))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn withdrawing_during_tls_setup_prevents_http_dispatch() {
    let (transport, listener, tls) = local_tls_transport().await;
    let request = Request::post(transport.approved_uri.clone()).body(Vec::new()).unwrap();
    let live = Arc::new(AtomicBool::new(true));
    let guard = live.clone();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        // Observe the ClientHello before refusing the next write beneath TLS.
        assert_eq!(socket.peek(&mut [0]).await.unwrap(), 1);
        live.store(false, Ordering::Release);
        if let Ok(mut stream) = tls.accept(socket).await {
            assert!(!matches!(stream.read(&mut [0]).await, Ok(1)));
        }
    });
    let authorized = test_authorized(request, Duration::from_secs(30));
    assert!(matches!(
        transport
            .send_guarded(authorized, Arc::new(move || guard.load(Ordering::Acquire)))
            .await,
        Err(ProviderTransportError::AuthorizationExpired(_))
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn withdrawal_stops_further_writes_on_a_connected_socket_before_hold_expiry() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let tcp = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let live = Arc::new(AtomicBool::new(true));
    let guard = live.clone();
    let hold = Duration::from_secs(30);
    let mut socket = DispatchSocket::new(
        tcp,
        SystemTime::now() + hold,
        Instant::now() + hold,
        Arc::new(move || guard.load(Ordering::Acquire)),
    );
    socket.write_all(b"allowed").await.unwrap();
    live.store(false, Ordering::Release);
    assert!(matches!(socket.write_all(b"withdrawn").await, Err(error) if is_hold_error(&error)));
    assert!(matches!(
        socket.write_vectored(&[io::IoSlice::new(b"withdrawn")]).await,
        Err(error) if is_hold_error(&error)
    ));
    drop(socket);
    let mut received = Vec::new();
    peer.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, b"allowed");
}

#[tokio::test]
async fn socket_refuses_application_writes_after_the_hold() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let tcp = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (mut peer, _) = listener.accept().await.unwrap();
    let mut socket = DispatchSocket::new(tcp, SystemTime::now(), Instant::now(), Arc::new(|| true));
    assert!(matches!(socket.write_all(b"fixture").await, Err(error) if is_hold_error(&error)));
    drop(socket);
    let mut received = Vec::new();
    peer.read_to_end(&mut received).await.unwrap();
    assert!(received.is_empty());
}

fn test_authorized(mut request: Request<Vec<u8>>, hold: Duration) -> AuthorizedModelRequest<Vec<u8>> {
    let mut header = HeaderValue::from_str(&nkeys::KeyPair::new_user().public_key()).unwrap();
    header.set_sensitive(true);
    request.headers_mut().insert(axum::http::header::AUTHORIZATION, header);
    AuthorizedModelRequest::test_request(request, SystemTime::now() + hold)
}

async fn local_tls_transport() -> (ProviderTransport, TcpListener, TlsAcceptor) {
    trogon_std::tls::install_default_crypto_provider();
    let certified = rcgen::generate_simple_self_signed(vec![PROVIDER_HOST.to_owned()]).unwrap();
    let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key.into())
        .unwrap();
    let tls = TlsAcceptor::from(Arc::new(config));

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let approved_uri = format!("https://{PROVIDER_HOST}:{}/v1/responses", address.port())
        .parse()
        .unwrap();
    // Private fixture construction keeps the production preflight's public-only policy intact.
    let mut roots = RootCertStore::empty();
    roots.add(certified.cert.der().clone()).unwrap();
    let tls_client = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let transport = ProviderTransport {
        approved_uri,
        addresses: vec![address],
        server_name: ServerName::try_from(PROVIDER_HOST).unwrap(),
        tls: TlsConnector::from(Arc::new(tls_client)),
        timeout: Duration::from_secs(5),
    };

    (transport, listener, tls)
}

pub(in crate::provider_connection) async fn read_request(
    stream: &mut TlsStream<TcpStream>,
    body_length: usize,
) -> (Vec<u8>, Vec<u8>) {
    let mut request = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 1024];
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0);
        request.extend_from_slice(&chunk[..read]);
        if let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break header_end + 4;
        }
        assert!(request.len() <= 4096);
    };
    let mut body = request.split_off(header_end);
    if body.len() < body_length {
        let mut remainder = vec![0_u8; body_length - body.len()];
        stream.read_exact(&mut remainder).await.unwrap();
        body.extend(remainder);
    }
    (request, body)
}
