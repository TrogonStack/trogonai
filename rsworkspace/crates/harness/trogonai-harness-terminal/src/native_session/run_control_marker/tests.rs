use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_listener::{NoPrivateListeners, PrivateConnection, PrivateListener, Received};

use super::*;

const NONCE: &str = "0123456789abcdef0123456789abcdef";
const SOCKET: &str = "/run/trogonai/control.sock";

fn control_args(event: &str) -> Vec<String> {
    vec![
        "trogonai".to_owned(),
        super::super::CONTROL_MODE.to_owned(),
        SOCKET.to_owned(),
        NONCE.to_owned(),
        event.to_owned(),
    ]
}

struct ScriptedConnection {
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
    fail_write: bool,
    ack: Vec<u8>,
}

impl ScriptedConnection {
    /// Returns the connection alongside a handle to what it will be
    /// sent, so a test can inspect the frame after the connection
    /// itself has moved into a boxed trait object it never gets back.
    fn acknowledging(ack: Vec<u8>) -> (Self, Arc<Mutex<Vec<Vec<u8>>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                sent: Arc::clone(&sent),
                fail_write: false,
                ack,
            },
            sent,
        )
    }

    fn failing_the_write() -> Self {
        Self {
            sent: Arc::new(Mutex::new(Vec::new())),
            fail_write: true,
            ack: Vec::new(),
        }
    }
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(&mut self, len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        assert_eq!(1, len, "the marker client reads exactly one ack byte");
        Ok(self.ack.clone())
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        unimplemented!("the marker client never relays a stream")
    }

    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
        if self.fail_write {
            return Err(PrivateListenerError::Failed("peer gone".to_owned()));
        }
        self.sent.lock().expect("never poisoned").push(bytes.to_vec());
        Ok(())
    }
}

struct OneShotListeners {
    connection: Mutex<Option<Result<ScriptedConnection, PrivateListenerError>>>,
}

impl OneShotListeners {
    fn ready(connection: ScriptedConnection) -> Self {
        Self {
            connection: Mutex::new(Some(Ok(connection))),
        }
    }

    fn refusing(error: PrivateListenerError) -> Self {
        Self {
            connection: Mutex::new(Some(Err(error))),
        }
    }
}

#[async_trait]
impl PrivateListeners for OneShotListeners {
    async fn bind(&self, _path: &Path) -> Result<Box<dyn PrivateListener>, PrivateListenerError> {
        unimplemented!("the marker client never binds a socket")
    }

    async fn is_listening(&self, _path: &Path) -> Result<bool, PrivateListenerError> {
        unimplemented!("the marker client never probes a socket")
    }

    async fn connect(
        &self,
        path: &Path,
        _within: Duration,
    ) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        assert_eq!(
            Path::new(SOCKET),
            path,
            "the marker client dials the socket its args name"
        );
        match self
            .connection
            .lock()
            .expect("never poisoned")
            .take()
            .expect("connect called at most once")
        {
            Ok(connection) => Ok(Box::new(connection)),
            Err(error) => Err(error),
        }
    }
}

#[test]
fn a_non_control_invocation_is_refused_before_anything_is_dialed() {
    let listeners = NoPrivateListeners;

    let result = block_on(run_control_marker(&listeners, &["trogonai".to_owned()]));

    assert!(matches!(result, Err(RunControlMarkerError::InvalidInvocation)));
}

#[test]
fn a_nonce_of_the_wrong_length_is_refused_before_anything_is_dialed() {
    let listeners = NoPrivateListeners;
    let mut args = control_args("shell-ready");
    args[3] = "too-short".to_owned();

    let result = block_on(run_control_marker(&listeners, &args));

    assert!(matches!(result, Err(RunControlMarkerError::InvalidInvocation)));
}

#[test]
fn an_unrecognised_event_name_is_refused_before_anything_is_dialed() {
    let listeners = NoPrivateListeners;
    let args = control_args("shell-restarted");

    let result = block_on(run_control_marker(&listeners, &args));

    assert!(matches!(result, Err(RunControlMarkerError::InvalidInvocation)));
}

#[test]
fn no_peer_at_the_control_socket_is_reported() {
    let listeners = OneShotListeners::refusing(PrivateListenerError::NoListener);

    let result = block_on(run_control_marker(&listeners, &control_args("shell-ready")));

    assert!(matches!(
        result,
        Err(RunControlMarkerError::Peer(PrivateListenerError::NoListener))
    ));
}

#[test]
fn a_peer_that_drops_the_marker_write_is_reported() {
    let listeners = OneShotListeners::ready(ScriptedConnection::failing_the_write());

    let result = block_on(run_control_marker(&listeners, &control_args("shell-ready")));

    assert!(matches!(result, Err(RunControlMarkerError::Peer(_))));
}

#[test]
fn a_shell_ready_marker_sends_the_nonce_followed_by_the_shell_ready_byte() {
    let (connection, sent) = ScriptedConnection::acknowledging(vec![1]);
    let listeners = OneShotListeners::ready(connection);

    let result = block_on(run_control_marker(&listeners, &control_args("shell-ready")));

    assert!(result.is_ok());
    let mut expected = NONCE.as_bytes().to_vec();
    expected.push(MarkerKind::ShellReady as u8);
    assert_eq!(vec![expected], *sent.lock().expect("never poisoned"));
}

#[test]
fn a_command_started_marker_sends_the_nonce_followed_by_the_command_started_byte() {
    let (connection, sent) = ScriptedConnection::acknowledging(vec![1]);
    let listeners = OneShotListeners::ready(connection);

    let result = block_on(run_control_marker(&listeners, &control_args("command-started")));

    assert!(result.is_ok());
    let mut expected = NONCE.as_bytes().to_vec();
    expected.push(MarkerKind::CommandStarted as u8);
    assert_eq!(vec![expected], *sent.lock().expect("never poisoned"));
}

#[test]
fn an_ack_byte_other_than_one_is_rejected() {
    let (connection, _sent) = ScriptedConnection::acknowledging(vec![0]);
    let listeners = OneShotListeners::ready(connection);

    let result = block_on(run_control_marker(&listeners, &control_args("shell-ready")));

    assert!(matches!(result, Err(RunControlMarkerError::Rejected)));
}

#[test]
fn an_empty_ack_is_rejected_rather_than_treated_as_success() {
    let (connection, _sent) = ScriptedConnection::acknowledging(vec![]);
    let listeners = OneShotListeners::ready(connection);

    let result = block_on(run_control_marker(&listeners, &control_args("shell-ready")));

    assert!(matches!(result, Err(RunControlMarkerError::Rejected)));
}
