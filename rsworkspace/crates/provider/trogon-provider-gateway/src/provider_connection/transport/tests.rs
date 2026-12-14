use std::net::Ipv4Addr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use tokio_rustls::server::TlsStream;

use super::*;

mod custody;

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

#[tokio::test]
async fn pins_vetted_addresses_and_denies_every_other_name() {
    let host = "provider.example".to_owned();
    let address = SocketAddr::from(([93, 184, 216, 34], 443));
    assert!(matches!(
        PinnedProviderAddresses::preflight(host.clone(), vec![address, (Ipv4Addr::LOCALHOST, 443).into()]),
        Err(ProviderTransportError::EgressDenied)
    ));
    let resolver = PinnedProviderAddresses::preflight(host, vec![address]).unwrap();
    let mut addresses = resolver.resolve("provider.example".parse().unwrap()).await.unwrap();
    assert_eq!(addresses.next(), Some(address));
    assert_eq!(addresses.next(), None);
    assert!(resolver.resolve("other.example".parse().unwrap()).await.is_err());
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
        transport.send_request(request).await,
        Err(ProviderTransportError::RedirectDenied)
    ));
    let listener = server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

async fn local_tls_transport() -> (ProviderTransport, TcpListener, TlsAcceptor) {
    trogon_std::tls::install_default_crypto_provider();
    let certified = rcgen::generate_simple_self_signed(vec![PROVIDER_HOST.to_owned()]).unwrap();
    let certificate = reqwest::Certificate::from_der(certified.cert.der()).unwrap();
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
    let url = provider_url(&approved_uri).unwrap();
    // Private fixture construction keeps the production preflight's public-only policy intact.
    let resolver = PinnedProviderAddresses {
        host: PROVIDER_HOST.to_owned(),
        addresses: vec![address],
    };
    let client = client_builder(resolver, Duration::from_secs(5))
        .add_root_certificate(certificate)
        .build()
        .unwrap();
    let transport = ProviderTransport {
        approved_uri: approved_uri.clone(),
        url,
        client,
    };

    (transport, listener, tls)
}

async fn read_request(stream: &mut TlsStream<TcpStream>, body_length: usize) -> (Vec<u8>, Vec<u8>) {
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
