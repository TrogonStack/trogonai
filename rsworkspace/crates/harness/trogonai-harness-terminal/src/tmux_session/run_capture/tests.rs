use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::private_listener::{NoPrivateListeners, PrivateConnection, Received};

use super::*;

const IDENTITY: &str = "0123456789abcdef0123456789abcdef";
const SOCKET: &str = "/run/trogonai/capture.sock";

fn capture_args() -> Vec<String> {
    vec![
        "trogonai".to_owned(),
        super::super::CAPTURE_MODE.to_owned(),
        SOCKET.to_owned(),
        IDENTITY.to_owned(),
    ]
}

struct ScriptedConnection {
    sent: Vec<Vec<u8>>,
    fail_after: Option<usize>,
}

impl ScriptedConnection {
    const fn new() -> Self {
        Self {
            sent: Vec::new(),
            fail_after: None,
        }
    }

    const fn failing_after(writes: usize) -> Self {
        Self {
            sent: Vec::new(),
            fail_after: Some(writes),
        }
    }
}

#[async_trait]
impl PrivateConnection for ScriptedConnection {
    async fn receive_exact(&mut self, _len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        unimplemented!("the capture relay never reads from its own connection")
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        unimplemented!("the capture relay never reads from its own connection")
    }

    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
        if self.fail_after == Some(self.sent.len()) {
            return Err(PrivateListenerError::Failed("peer gone".to_owned()));
        }
        self.sent.push(bytes.to_vec());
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
    async fn bind(
        &self,
        _path: &Path,
    ) -> Result<Box<dyn trogonai_harness_host::private_listener::PrivateListener>, PrivateListenerError> {
        unimplemented!("the capture relay never binds a socket")
    }

    async fn is_listening(&self, _path: &Path) -> Result<bool, PrivateListenerError> {
        unimplemented!("the capture relay never probes a socket")
    }

    async fn connect(
        &self,
        path: &Path,
        _within: Duration,
    ) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        assert_eq!(Path::new(SOCKET), path, "the relay dials the socket its args name");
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

struct ScriptedStdin {
    chunks: VecDeque<Vec<u8>>,
}

impl ScriptedStdin {
    fn of(chunks: Vec<&[u8]>) -> Self {
        Self {
            chunks: chunks.into_iter().map(<[u8]>::to_vec).collect(),
        }
    }
}

#[async_trait(?Send)]
impl StandardInput for ScriptedStdin {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        match self.chunks.pop_front() {
            Some(chunk) => {
                buffer[..chunk.len()].copy_from_slice(&chunk);
                Ok(chunk.len())
            }
            None => Ok(0),
        }
    }
}

#[test]
fn a_non_capture_invocation_is_refused_before_anything_is_dialed() {
    let listeners = NoPrivateListeners;
    let mut stdin = ScriptedStdin::of(vec![]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };

    let result = block_on(run_capture(&mut seams, &["trogonai".to_owned()]));

    assert!(matches!(result, Err(RunCaptureError::InvalidInvocation)));
}

#[test]
fn a_relative_socket_path_is_refused_the_same_way_the_contract_refuses_it() {
    let listeners = NoPrivateListeners;
    let mut stdin = ScriptedStdin::of(vec![]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };
    let args = vec![
        "trogonai".to_owned(),
        super::super::CAPTURE_MODE.to_owned(),
        "relative/path".to_owned(),
        IDENTITY.to_owned(),
    ];

    let result = block_on(run_capture(&mut seams, &args));

    assert!(matches!(result, Err(RunCaptureError::InvalidInvocation)));
}

#[test]
fn a_malformed_identity_is_refused_before_anything_is_dialed() {
    let listeners = NoPrivateListeners;
    let mut stdin = ScriptedStdin::of(vec![]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };
    let args = vec![
        "trogonai".to_owned(),
        super::super::CAPTURE_MODE.to_owned(),
        SOCKET.to_owned(),
        "not-hex".to_owned(),
    ];

    let result = block_on(run_capture(&mut seams, &args));

    assert!(matches!(result, Err(RunCaptureError::InvalidInvocation)));
}

#[test]
fn no_peer_at_the_socket_is_reported_rather_than_drained_quietly() {
    let listeners = OneShotListeners::refusing(PrivateListenerError::NoListener);
    let mut stdin = ScriptedStdin::of(vec![]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };

    let result = block_on(run_capture(&mut seams, &capture_args()));

    assert!(matches!(
        result,
        Err(RunCaptureError::Peer(PrivateListenerError::NoListener))
    ));
}

#[test]
fn a_peer_that_drops_the_identity_write_is_reported() {
    let connection = ScriptedConnection::failing_after(0);
    let listeners = OneShotListeners::ready(connection);
    let mut stdin = ScriptedStdin::of(vec![]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };

    let result = block_on(run_capture(&mut seams, &capture_args()));

    assert!(matches!(result, Err(RunCaptureError::Peer(_))));
}

#[test]
fn standard_input_is_relayed_until_it_ends() {
    let connection = ScriptedConnection::new();
    let listeners = OneShotListeners::ready(connection);
    let mut stdin = ScriptedStdin::of(vec![b"hello ", b"pane"]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };

    let result = block_on(run_capture(&mut seams, &capture_args()));

    assert!(result.is_ok());
}

#[test]
fn the_peer_going_away_mid_relay_is_reported_rather_than_drained_quietly() {
    let connection = ScriptedConnection::failing_after(1);
    let listeners = OneShotListeners::ready(connection);
    let mut stdin = ScriptedStdin::of(vec![b"hello ", b"pane"]);
    let mut seams = CaptureSeams {
        listeners: &listeners,
        stdin: &mut stdin,
    };

    let result = block_on(run_capture(&mut seams, &capture_args()));

    assert!(matches!(result, Err(RunCaptureError::Peer(_))));
}
