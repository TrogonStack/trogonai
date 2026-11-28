//! A unix-domain socket this machine listens on, or dials, for itself.
//!
//! `trogonai-harness-terminal` is in the wasm32 build set and cannot name a socket, so this
//! is a trait here with its syscalls in `trogonai-harness-host-native`, the same reason
//! [`crate::terminal_session`] exists.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::current_process::UserId;
use crate::process_lineage::ProcessId;

/// Why a private socket could not be bound, accepted from, or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivateListenerError {
    /// This host has no local sockets to bind.
    #[error("this host cannot bind a local socket")]
    Unsupported,
    /// The socket could not be bound where it was asked to be.
    #[error("the socket could not be bound: {0}")]
    Refused(String),
    /// A bound socket, an accepted connection, or a probe failed outright.
    #[error("the socket failed: {0}")]
    Failed(String),
    /// Nothing accepted a dial at the path before the time given ran out.
    ///
    /// Distinct from [`Self::Failed`]: a unix socket's connect either
    /// succeeds or fails at once, so this is not a slow peer, it is the
    /// answer after retrying for as long as asked and finding nobody there.
    #[error("nothing was listening at the socket")]
    NoListener,
}

/// One read from an accepted connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// These bytes arrived.
    Bytes(Vec<u8>),
    /// Nothing arrived before the deadline.
    ///
    /// Not a failure: a connection accepted for an ongoing relay, such as the
    /// bytes `tmux` pipes out of a pane, is read this way in a loop for as
    /// long as it stays open, and most of those reads see nothing new.
    TimedOut,
    /// The peer closed the connection.
    Closed,
}

/// Who holds the other end of an accepted connection.
///
/// Answered here as one value from one call to [`PrivateConnection::peer_owner`], rather than
/// as two separate calls one per field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerOwner {
    /// The account the peer is running as.
    pub uid: UserId,
    /// The peer's process id, where the platform's credential call reports
    /// one.
    pub pid: Option<ProcessId>,
}

/// Something that can bind a socket for itself, and ask about sockets bound
/// by others.
#[async_trait]
pub trait PrivateListeners: Send + Sync {
    /// Binds a socket at `path`, owner-only, replacing whatever was there.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Unsupported`] on a host with no local
    /// sockets, and [`PrivateListenerError::Refused`] when this host has them
    /// and still could not bind this one.
    async fn bind(&self, path: &Path) -> Result<Box<dyn PrivateListener>, PrivateListenerError>;

    /// Whether anything is listening at `path`, without becoming its peer.
    ///
    /// What a caller asks before deciding whether a session's backend is still alive or needs
    /// to be started over.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Unsupported`] on a host with no local
    /// sockets, and [`PrivateListenerError::Failed`] when the probe itself
    /// could not be made, which says nothing about whether a listener is
    /// there.
    async fn is_listening(&self, path: &Path) -> Result<bool, PrivateListenerError>;

    /// Dials the socket bound at `path`, retrying until `within` elapses.
    ///
    /// A caller wanting one try rather than a wait passes a small `within`.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Unsupported`] on a host with no local
    /// sockets, and [`PrivateListenerError::NoListener`] when nothing
    /// accepted a connection before `within` elapsed.
    async fn connect(&self, path: &Path, within: Duration) -> Result<Box<dyn PrivateConnection>, PrivateListenerError>;
}

/// A socket this process bound and is listening on.
#[async_trait]
pub trait PrivateListener: Send + Sync {
    /// Waits up to `within` for a connection, and takes it.
    ///
    /// Answers `Ok(None)` rather than blocking past `within`, so a caller
    /// polling this alongside a child process or a termination watch keeps
    /// deciding whether the wait is still wanted.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Failed`] when the socket itself broke.
    async fn accept(&self, within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError>;
}

/// A connection this process accepted on its own socket.
#[async_trait]
pub trait PrivateConnection: Send {
    /// Reads exactly `len` bytes, waiting up to `within` for all of them.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Failed`] when the deadline passed or
    /// the peer closed before `len` bytes arrived.
    async fn receive_exact(&mut self, len: usize, within: Duration) -> Result<Vec<u8>, PrivateListenerError>;

    /// Reads whatever the peer has sent since the last call, waiting up to
    /// `within` for something to arrive.
    ///
    /// For the connection that outlives its handshake: `tmux`'s capture
    /// socket keeps relaying a pane's output for as long as the pane runs,
    /// and this is read in a loop the way [`crate::terminal_session::TerminalHandle::events`]
    /// reads a pty.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Failed`] when the socket broke.
    async fn receive(&mut self, within: Duration) -> Result<Received, PrivateListenerError>;

    /// Writes `bytes` back to the peer.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Failed`] when the write failed.
    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError>;

    /// Who holds the other end of this connection.
    ///
    /// Defaulted to [`PrivateListenerError::Unsupported`] because most implementors of this
    /// trait are test doubles with no peer to report on; a platform connection that can answer
    /// overrides it.
    ///
    /// Not an `async fn`, unlike the rest of this trait: every implementor
    /// answers this from one or two syscalls on the connection's own file
    /// descriptor, nothing here ever waits on the peer.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Unsupported`] on a connection with no
    /// way to ask its platform who its peer is, and
    /// [`PrivateListenerError::Failed`] when the platform call itself failed.
    fn peer_owner(&self) -> Result<PeerOwner, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    /// Sets how long a write to the peer may block before giving up.
    ///
    /// Defaulted to doing nothing and reporting success, for the same test doubles
    /// [`Self::peer_owner`] defaults for.
    ///
    /// Not an `async fn`, for the same reason [`Self::peer_owner`] is not:
    /// setting a socket option never waits on the peer.
    ///
    /// # Errors
    ///
    /// Returns [`PrivateListenerError::Failed`] when the platform refused
    /// the timeout.
    fn set_send_timeout(&mut self, timeout: Duration) -> Result<(), PrivateListenerError> {
        let _ = timeout;
        Ok(())
    }
}

/// A private-socket seam for hosts with none to bind.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPrivateListeners;

#[async_trait]
impl PrivateListeners for NoPrivateListeners {
    async fn bind(&self, _path: &Path) -> Result<Box<dyn PrivateListener>, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn is_listening(&self, _path: &Path) -> Result<bool, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn connect(
        &self,
        _path: &Path,
        _within: Duration,
    ) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_local_sockets_says_so_rather_than_failing_obscurely() {
        let bound = futures_executor::block_on(NoPrivateListeners.bind(Path::new("/tmp/trogonai-control.sock")));
        assert_eq!(bound.err(), Some(PrivateListenerError::Unsupported));
    }

    #[test]
    fn a_host_with_no_local_sockets_refuses_a_dial_the_same_way_it_refuses_a_bind() {
        let dialed = futures_executor::block_on(
            NoPrivateListeners.connect(Path::new("/tmp/trogonai-control.sock"), Duration::from_millis(1)),
        );
        assert_eq!(dialed.err(), Some(PrivateListenerError::Unsupported));
    }
}
