/// A NATS client that refuses every server that does not offer TLS, on the first connect, every reconnect and every
/// discovered server. Only [`connect`](Self::connect) makes one, so holding one shows the requirement was set.
#[derive(Debug, Clone)]
pub struct TlsRequiredClient(async_nats::Client);

impl TlsRequiredClient {
    /// Connects with `options` and TLS required. `options` that set `tls_optional()` fail to connect.
    pub async fn connect(
        options: async_nats::ConnectOptions,
        addrs: impl async_nats::ToServerAddrs,
    ) -> Result<Self, async_nats::ConnectError> {
        options.require_tls(true).connect(addrs).await.map(Self)
    }

    /// The client, for the other work that shares this connection.
    pub fn client(&self) -> &async_nats::Client {
        &self.0
    }
}
