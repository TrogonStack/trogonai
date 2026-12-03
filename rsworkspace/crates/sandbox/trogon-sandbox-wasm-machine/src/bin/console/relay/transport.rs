use super::{CONTINUE, MAX_FRAME, RelayError, credit, parse};
use futures_util::{SinkExt, StreamExt};
use std::{thread, time::Duration};
use tokio::{
    net::TcpStream,
    runtime,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{
        Message,
        client::IntoClientRequest,
        http::{HeaderValue, Request, header::ORIGIN},
        protocol::WebSocketConfig,
    },
};
use url::Url;

const CHANNEL_FRAMES: usize = 16;
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(super) struct Transport {
    outgoing: mpsc::Sender<Vec<u8>>,
    pub(super) incoming: mpsc::Receiver<Vec<u8>>,
    cancel: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

fn request(endpoint: &str, origin: Option<&str>) -> Result<Request<()>, RelayError> {
    let url = Url::parse(endpoint).map_err(|_| RelayError::Endpoint)?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "wss" || url.scheme() == "ws" && loopback)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || endpoint
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(RelayError::Endpoint);
    }
    let mut req = url.as_str().into_client_request().map_err(|_| RelayError::Endpoint)?;
    if let Some(input) = origin {
        let parsed = Url::parse(input).map_err(|_| RelayError::Origin)?;
        if !matches!(parsed.scheme(), "https" | "http")
            || parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || parsed.path() != "/"
            || input.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return Err(RelayError::Origin);
        }
        let header = HeaderValue::from_str(&parsed.origin().ascii_serialization()).map_err(|_| RelayError::Origin)?;
        req.headers_mut().insert(ORIGIN, header);
    }
    Ok(req)
}

async fn handshake(req: Request<()>) -> Result<(Socket, u32), RelayError> {
    let config = WebSocketConfig::default()
        .read_buffer_size(16 << 10)
        .write_buffer_size(0)
        .max_write_buffer_size(1 << 20)
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME));
    let (mut ws, _) = connect_async_with_config(req, Some(config), true)
        .await
        .map_err(|_| RelayError::Handshake)?;
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(packet))) => {
                let (kind, id, payload) = parse(&packet).map_err(|_| RelayError::Handshake)?;
                if kind != CONTINUE || id != 0 {
                    return Err(RelayError::Handshake);
                }
                return Ok((ws, credit(payload).ok_or(RelayError::Handshake)?));
            }
            Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(|_| RelayError::Handshake)?,
            Some(Ok(Message::Pong(_))) => {}
            _ => return Err(RelayError::Handshake),
        }
    }
}

impl Transport {
    #[cfg(test)]
    pub(super) fn fixture() -> (Self, mpsc::Receiver<Vec<u8>>, mpsc::Sender<Vec<u8>>) {
        let (outgoing, sent) = mpsc::channel(CHANNEL_FRAMES);
        let (received, incoming) = mpsc::channel(CHANNEL_FRAMES);
        let (cancel, _stopped) = oneshot::channel();
        (
            Self {
                outgoing,
                incoming,
                cancel: Some(cancel),
                worker: None,
            },
            sent,
            received,
        )
    }

    pub(super) fn open(endpoint: &str, origin: Option<&str>) -> Result<(Self, u32), RelayError> {
        let req = request(endpoint, origin)?;
        if req.uri().scheme_str() == Some("wss") && rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
        let rt = runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let (send, mut outbound) = mpsc::channel::<Vec<u8>>(CHANNEL_FRAMES);
        let (inbound, receive) = mpsc::channel(CHANNEL_FRAMES);
        let (stop, stopped) = oneshot::channel();
        let (mut socket, credits) = rt
            .block_on(async { timeout(OPEN_TIMEOUT, handshake(req)).await })
            .map_err(|_| RelayError::Timeout)??;
        let worker = thread::Builder::new().name("sandbox-wisp".into()).spawn(move || {
            rt.block_on(async {
                let run = async {
                    loop {
                        tokio::select! {
                            packet = outbound.recv() => {
                                let Some(packet) = packet else { break; };
                                if socket.send(Message::Binary(packet.into())).await.is_err() { break; }
                            }
                            event = socket.next() => match event {
                                Some(Ok(Message::Binary(packet))) => {
                                    if parse(&packet).is_err() || inbound.send(packet.to_vec()).await.is_err() { break; }
                                }
                                Some(Ok(Message::Ping(_))) => { if socket.flush().await.is_err() { break; } }
                                Some(Ok(Message::Pong(_))) => {}
                                _ => break,
                            },
                        }
                    }
                };
                tokio::select! { _ = stopped => {}, () = run => {} }
                let _ = timeout(Duration::from_millis(200), socket.close(None)).await;
            });
            rt.shutdown_timeout(Duration::from_millis(200));
        })?;
        Ok((
            Self {
                outgoing: send,
                incoming: receive,
                cancel: Some(stop),
                worker: Some(worker),
            },
            credits,
        ))
    }

    pub(super) fn send(&self, packet: Vec<u8>) -> bool {
        self.cancel.is_some() && self.outgoing.try_send(packet).is_ok()
    }

    pub(super) fn ready(&self) -> bool {
        self.cancel.is_none() || self.outgoing.is_closed() || self.outgoing.capacity() > 0
    }

    pub(super) fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_secure_remote_relays_and_rejects_credentials_or_fragments() {
        for endpoint in [
            "ws://127.0.0.1:8000/relay",
            "ws://localhost/",
            "ws://[::1]:9000/",
            "wss://relay.example.org/",
        ] {
            assert!(request(endpoint, None).is_ok(), "{endpoint}");
        }
        for endpoint in [
            "ws://relay.example.org/",
            "http://127.0.0.1/",
            "wss://user:password@relay.example.org/",
            "wss://relay.example.org/#fragment",
            "wss://relay.example.org/\r\nInjected: yes",
        ] {
            assert!(
                matches!(request(endpoint, None), Err(RelayError::Endpoint)),
                "{endpoint}"
            );
        }
    }

    #[test]
    fn origin_is_an_origin_and_cannot_inject_headers() -> Result<(), RelayError> {
        let valid = request("wss://relay.example.org/", Some("https://console.example.org:443/"))?;
        assert_eq!(
            valid.headers().get(ORIGIN).and_then(|value| value.to_str().ok()),
            Some("https://console.example.org")
        );
        for origin in [
            "https://console.example.org/path",
            "https://console.example.org/?query",
            "https://user@console.example.org/",
            "file:///console",
            "https://console.example.org/\r\nInjected: yes",
        ] {
            assert!(
                matches!(
                    request("wss://relay.example.org/", Some(origin)),
                    Err(RelayError::Origin)
                ),
                "{origin}"
            );
        }
        Ok(())
    }
}
