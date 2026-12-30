//! A loopback TLS server that reports what each client negotiated.

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{NamedGroup, ServerConfig, ServerConnection};

/// Generous, so a loaded machine does not fail a test that only needs a handshake.
const WAIT: Duration = Duration::from_secs(30);

/// Records the key exchange group of every connection.
///
/// Its certificate is self-signed for `localhost`, so a client under test
/// refuses it. The group is settled before the certificate is read, which lets
/// a client that trusts only public roots be observed as it is configured.
pub struct KeyExchangeRecorder {
    address: SocketAddr,
    groups: Receiver<Option<NamedGroup>>,
}

impl KeyExchangeRecorder {
    /// Starts the server on a free loopback port. Its thread is detached and
    /// serves until the test process exits.
    pub fn start() -> Self {
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der()));
        // A rustls server takes the first group in the client's order, so its
        // own order does not matter.
        let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![identity.cert.der().clone()], key)
            .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        #[cfg_attr(
            dylint_lib = "trogon_dylint_lints",
            allow(
                unbounded_channel,
                reason = "tests read one result per loopback handshake and the recorder must accept retries before the client returns"
            )
        )]
        let (sender, groups) = channel();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut connection = ServerConnection::new(Arc::clone(&config)).unwrap();
                socket.set_read_timeout(Some(WAIT)).unwrap();
                // The client's refusal of the certificate surfaces here.
                let _ = connection.complete_io(&mut socket);
                let group = connection.negotiated_key_exchange_group().map(|group| group.name());
                if sender.send(group).is_err() {
                    return;
                }
            }
        });
        Self { address, groups }
    }

    /// Where the server listens.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The group of the next connection in arrival order, `None` when its
    /// handshake ended before one was settled.
    pub fn next_group(&self) -> Option<NamedGroup> {
        self.groups.recv_timeout(WAIT).unwrap()
    }
}
