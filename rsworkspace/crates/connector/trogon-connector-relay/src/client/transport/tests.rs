#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantId, ConnectionGrantRef, InvocationId, ProjectResourceParent, ProxyBindingId,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::client::{RelayConfirmationKey, RelayFetch, RelayFetchClient};

fn signed_request(origin: &str) -> SignedRelayRequest {
    let key = RelayConfirmationKey::from_seed([11; 32]).unwrap();
    let signer = RelayFetchClient::new(
        origin,
        key,
        HttpsRelayTransport {
            client: reqwest::Client::new(),
        },
    )
    .unwrap();
    signer
        .sign(&RelayFetch::get(
            ConnectionGrantRef {
                grant_id: ConnectionGrantId {
                    value: "grant-a".to_owned(),
                }
                .into(),
                resource_parent: ProjectResourceParent {
                    project_id: ProjectId {
                        value: "custody-project".to_owned(),
                    }
                    .into(),
                }
                .into(),
            },
            ProxyBindingId {
                value: "binding-a".to_owned(),
            },
            InvocationId {
                value: "invocation-a".to_owned(),
            },
            "/api/files.info?file=F1",
            1_000,
            1_030,
        ))
        .unwrap()
}

#[tokio::test]
async fn an_unknown_length_response_stops_at_the_streaming_limit() {
    trogon_std::tls::install_default_crypto_provider();
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
    let server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key.into())
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut tls = acceptor.accept(stream).await.unwrap();
        let mut received = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !received.windows(4).any(|window| window == b"\r\n\r\n") {
            match tls.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(read) => received.extend_from_slice(&buffer[..read]),
            }
            if received.len() > 64 * 1024 {
                return;
            }
        }
        let mut response = BufWriter::new(tls);
        let body = vec![b'x'; MAX_RELAY_RESPONSE_BYTES];
        let head = format!(
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\ncontent-type: application/octet-stream\r\n\r\n{:X}\r\n",
            body.len()
        );
        // Withhold the terminating chunk so the client must reject the extra byte before EOF.
        if response.write_all(head.as_bytes()).await.is_err()
            || response.write_all(&body).await.is_err()
            || response.write_all(b"\r\n1\r\nx\r\n").await.is_err()
            || response.flush().await.is_err()
        {
            return;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let origin = format!("https://127.0.0.1:{}", address.port());
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let transport = HttpsRelayTransport { client };

    let result = transport.send(signed_request(&origin)).await;
    server.abort();

    assert!(matches!(result, Err(RelayTransportError::ResponseTooLarge)));
}
