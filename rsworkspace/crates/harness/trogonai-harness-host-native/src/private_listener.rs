//! Unix-domain sockets this process binds and listens on for itself.
//!
//! Five `trogonai_harness_host::private_listener` ideas, five platform primitives:
//! [`std::os::unix::net::UnixListener::bind`] with a stale path removed
//! first and its mode narrowed to owner-only, a nonblocking
//! [`UnixListener::accept`] polled until a deadline the way
//! [`crate::process::NativeProcessSpawn`] polls a deadlined wait,
//! [`UnixStream::connect`] retried on the same kind of poll for a dial, a
//! deadlined [`std::os::unix::net::UnixStream::read`] for a fixed-size
//! frame or for whatever a long-lived connection has sent since the last
//! read, and a connect-and-drop probe for whether anything is listening.

use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::unix_socket::{self, READ_POLL_INTERVAL, yield_once};
use async_trait::async_trait;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use nix::sys::socket::{getsockopt, sockopt};
#[cfg(target_os = "macos")]
use nix::unistd::getpeereid;
use trogonai_harness_host::{
    PeerOwner, PrivateConnection, PrivateListener, PrivateListenerError, PrivateListeners, ProcessId, Received, UserId,
};

mod constants;
use constants::{ACCEPT_POLL_INTERVAL, CONNECT_POLL_INTERVAL};

/// Private sockets bound directly on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativePrivateListeners;

impl NativePrivateListeners {
    /// A binder that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl PrivateListeners for NativePrivateListeners {
    async fn bind(&self, path: &Path) -> Result<Box<dyn PrivateListener>, PrivateListenerError> {
        if path.exists() {
            std::fs::remove_file(path).map_err(|error| PrivateListenerError::Refused(error.to_string()))?;
        }
        let listener = UnixListener::bind(path).map_err(|error| PrivateListenerError::Refused(error.to_string()))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| PrivateListenerError::Refused(error.to_string()))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| PrivateListenerError::Refused(error.to_string()))?;
        Ok(Box::new(NativePrivateListener { listener }))
    }

    async fn is_listening(&self, path: &Path) -> Result<bool, PrivateListenerError> {
        match UnixStream::connect(path) {
            Ok(_) => Ok(true),
            Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => {
                Ok(false)
            }
            Err(error) => Err(PrivateListenerError::Failed(error.to_string())),
        }
    }

    async fn connect(&self, path: &Path, within: Duration) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        let deadline = Instant::now() + within;
        loop {
            if let Ok(stream) = UnixStream::connect(path) {
                return Ok(Box::new(NativePrivateConnection { stream }));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PrivateListenerError::NoListener);
            }
            std::thread::sleep(CONNECT_POLL_INTERVAL.min(remaining));
            yield_once().await;
        }
    }
}

/// A socket this process bound, polled for connections rather than blocked on.
struct NativePrivateListener {
    listener: UnixListener,
}

#[async_trait]
impl PrivateListener for NativePrivateListener {
    async fn accept(&self, within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError> {
        let deadline = Instant::now() + within;
        loop {
            match self.listener.accept() {
                Ok((stream, _peer)) => {
                    // The listener polls, so it is non-blocking; on the BSDs a
                    // socket accepted from one inherits that flag, where on
                    // Linux it does not. A connection that kept it would fail
                    // any write larger than the socket buffer with `EAGAIN`
                    // rather than blocking until it drained, and its receive
                    // deadline would not be honoured at all.
                    stream
                        .set_nonblocking(false)
                        .map_err(|error| PrivateListenerError::Failed(error.to_string()))?;
                    return Ok(Some(Box::new(NativePrivateConnection { stream })));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(PrivateListenerError::Failed(error.to_string())),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            std::thread::sleep(ACCEPT_POLL_INTERVAL.min(remaining));
            yield_once().await;
        }
    }
}

fn set_read_deadline(stream: &UnixStream, within: Duration) -> Result<(), PrivateListenerError> {
    unix_socket::set_read_deadline(stream, within).map_err(|error| PrivateListenerError::Failed(error.to_string()))
}

/// A connection this process accepted on its own socket.
struct NativePrivateConnection {
    stream: UnixStream,
}

#[async_trait]
impl PrivateConnection for NativePrivateConnection {
    async fn receive_exact(&mut self, len: usize, within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        let deadline = Instant::now() + within;
        let mut buffer = vec![0_u8; len];
        let mut filled = 0;
        while filled < len {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PrivateListenerError::Failed(
                    "the frame did not arrive before the deadline".to_owned(),
                ));
            }
            set_read_deadline(&self.stream, READ_POLL_INTERVAL.min(remaining))?;
            match self.stream.read(&mut buffer[filled..]) {
                Ok(0) => {
                    return Err(PrivateListenerError::Failed(
                        "the peer closed before the frame arrived".to_owned(),
                    ));
                }
                Ok(count) => filled += count,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                    ) =>
                {
                    yield_once().await
                }
                Err(error) => return Err(PrivateListenerError::Failed(error.to_string())),
            }
        }
        Ok(buffer)
    }

    async fn receive(&mut self, within: Duration) -> Result<Received, PrivateListenerError> {
        let deadline = Instant::now() + within;
        let mut buffer = [0_u8; 4096];
        loop {
            // Read in short slices and yield between them, as `receive_exact`
            // does, so a cancel or a deadline sharing this thread gets to run
            // while the relay is quiet.
            set_read_deadline(
                &self.stream,
                READ_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
            )?;
            match self.stream.read(&mut buffer) {
                Ok(0) => return Ok(Received::Closed),
                Ok(count) => return Ok(Received::Bytes(buffer[..count].to_vec())),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                    ) =>
                {
                    yield_once().await;
                    if Instant::now() >= deadline {
                        return Ok(Received::TimedOut);
                    }
                }
                Err(error) => return Err(PrivateListenerError::Failed(error.to_string())),
            }
        }
    }

    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
        self.stream
            .write_all(bytes)
            .map_err(|error| PrivateListenerError::Failed(error.to_string()))
    }

    #[cfg(target_os = "macos")]
    fn peer_owner(&self) -> Result<PeerOwner, PrivateListenerError> {
        let (uid, _gid) = getpeereid(&self.stream).map_err(|errno| PrivateListenerError::Failed(errno.to_string()))?;
        let pid = getsockopt(&self.stream, sockopt::LocalPeerPid)
            .ok()
            .and_then(ProcessId::new);
        Ok(PeerOwner {
            uid: UserId::new(uid.as_raw()),
            pid,
        })
    }

    #[cfg(target_os = "linux")]
    fn peer_owner(&self) -> Result<PeerOwner, PrivateListenerError> {
        let credentials = getsockopt(&self.stream, sockopt::PeerCredentials)
            .map_err(|errno| PrivateListenerError::Failed(errno.to_string()))?;
        Ok(PeerOwner {
            uid: UserId::new(credentials.uid()),
            pid: ProcessId::new(credentials.pid()),
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn peer_owner(&self) -> Result<PeerOwner, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    fn set_send_timeout(&mut self, timeout: Duration) -> Result<(), PrivateListenerError> {
        self.stream
            .set_write_timeout(Some(timeout))
            .map_err(|error| PrivateListenerError::Failed(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
