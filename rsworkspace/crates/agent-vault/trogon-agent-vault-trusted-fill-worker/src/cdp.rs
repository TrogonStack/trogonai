//! A small Chrome DevTools Protocol client over one page's WebSocket.
//!
//! It speaks only what the worker needs, one command at a time: commands are
//! sent and their response awaited before the next, and events are skipped.
//! Text for a field goes through [`CdpClient::insert_text`], which writes the
//! `Input.insertText` message itself so the text is serialized into a
//! zeroizing buffer and appears nowhere else.

use std::io::Write as _;
use std::time::Duration;

use bytes::Bytes;
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use zeroize::Zeroizing;

/// Why a command did not complete. None of these carry command parameters.
#[derive(Debug, thiserror::Error)]
pub enum CdpError {
    #[error("could not connect to the browser")]
    Connect,
    #[error("the browser connection closed")]
    Closed,
    #[error("'{0}' timed out")]
    Timeout(String),
    #[error("the browser sent something that is not a protocol message")]
    Protocol,
    #[error("'{method}' failed with code {code}")]
    Command { method: String, code: i64 },
}

/// One connected page.
pub struct CdpClient {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    command_timeout: Duration,
}

impl std::fmt::Debug for CdpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpClient")
            .field("next_id", &self.next_id)
            .finish_non_exhaustive()
    }
}

impl CdpClient {
    /// Connects to a page's `ws://` DevTools endpoint.
    pub async fn connect(url: &str, command_timeout: Duration) -> Result<Self, CdpError> {
        let (socket, _) = timeout(command_timeout, tokio_tungstenite::connect_async(url))
            .await
            .map_err(|_| CdpError::Timeout("connect".to_owned()))?
            .map_err(|_| CdpError::Connect)?;
        Ok(Self {
            socket,
            next_id: 1,
            command_timeout,
        })
    }

    /// Runs a command whose parameters hold no secret and returns its result.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, CdpError> {
        let id = self.take_id();
        let message = json!({ "id": id, "method": method, "params": params }).to_string();
        self.send(Message::text(message)).await?;
        self.response(id, method).await
    }

    /// Types `text` into the focused field with `Input.insertText`. `text` may
    /// be a secret: the message is built in a zeroizing buffer and the text is
    /// never placed in a `Value` or a log field.
    pub async fn insert_text(&mut self, text: &str) -> Result<(), CdpError> {
        const METHOD: &str = "Input.insertText";
        let id = self.take_id();
        // Escaping grows a control byte to six, so this never reallocates,
        // and a reallocation would leave an unzeroed copy behind.
        let mut buffer = Zeroizing::new(Vec::with_capacity(text.len().saturating_mul(6).saturating_add(96)));
        write!(buffer, r#"{{"id":{id},"method":"{METHOD}","params":{{"text":"#).map_err(|_| CdpError::Protocol)?;
        serde_json::to_writer(&mut *buffer, text).map_err(|_| CdpError::Protocol)?;
        buffer.extend_from_slice(b"}}");
        let payload = Utf8Bytes::try_from(Bytes::copy_from_slice(&buffer)).map_err(|_| CdpError::Protocol)?;
        self.send(Message::Text(payload)).await?;
        self.response(id, METHOD).await.map(drop)
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn send(&mut self, message: Message) -> Result<(), CdpError> {
        timeout(self.command_timeout, self.socket.send(message))
            .await
            .map_err(|_| CdpError::Timeout("send".to_owned()))?
            .map_err(|_| CdpError::Closed)
    }

    async fn response(&mut self, id: u64, method: &str) -> Result<Value, CdpError> {
        let wait = async {
            loop {
                let message = self
                    .socket
                    .next()
                    .await
                    .ok_or(CdpError::Closed)?
                    .map_err(|_| CdpError::Closed)?;
                let text = match message {
                    Message::Text(text) => text,
                    Message::Close(_) => return Err(CdpError::Closed),
                    _ => continue,
                };
                let mut value: Value = serde_json::from_str(text.as_str()).map_err(|_| CdpError::Protocol)?;
                if value.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(error) = value.get("error") {
                    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                    return Err(CdpError::Command {
                        method: method.to_owned(),
                        code,
                    });
                }
                return Ok(value.get_mut("result").map_or(Value::Null, Value::take));
            }
        };
        timeout(self.command_timeout, wait)
            .await
            .map_err(|_| CdpError::Timeout(method.to_owned()))?
    }

    /// Closes the connection. The page stays open.
    pub async fn close(mut self) {
        let _ = self.socket.close(None).await;
    }
}
