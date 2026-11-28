//! Catching one browser redirect on a socket bound to this machine.
//!
//! An OAuth authorization sends a person to a browser and gets the grant back
//! by having the browser fetch a URL on this machine. The socket, the one
//! request it answers and the reply it writes are all here rather than above,
//! because the alternative is a byte-stream seam nothing else in the workspace
//! would use, and because a host with no sockets to bind can then say so in one
//! place.

use std::time::Duration;

use async_trait::async_trait;

use crate::CancelToken;

/// Why a redirect back to this machine could not be caught.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoopbackError {
    /// This host has no sockets to bind.
    #[error("this host cannot listen for a browser redirect")]
    Unsupported,
    /// No socket could be bound to listen on.
    #[error("no loopback socket could be opened: {0}")]
    NotOpened(String),
    /// Nothing arrived before the caller's budget ran out.
    #[error("no browser redirect arrived in time")]
    TimedOut,
    /// The caller stopped waiting.
    #[error("the wait for a browser redirect was cancelled")]
    Cancelled,
    /// Something arrived, and it was not the request being waited for.
    #[error("what reached the loopback socket was not the expected request")]
    Unexpected,
    /// The socket failed while the request was being read or answered.
    #[error("the loopback socket failed: {0}")]
    Failed(String),
}

/// A socket on this machine, held open for one browser redirect.
#[async_trait]
pub trait Loopback: Send + Sync {
    /// The port it is listening on.
    ///
    /// The port is asked for rather than chosen, because a redirect URI has to
    /// name the port before anything is sent anywhere and a port picked in
    /// advance is a port something else may already hold.
    fn port(&self) -> u16;

    /// Limits the redirect that ends the wait to one carrying `state`.
    ///
    /// Anything else that reaches the socket is answered as not found and
    /// waited past. Until this is called every redirect for the path counts,
    /// which is what a caller that checks the state itself gets. A host that
    /// cannot tell redirects apart keeps the default, which ignores it.
    fn expect_state(&self, state: &str) {
        let _ = state;
    }

    /// Waits for the browser, and answers with the target it asked for.
    ///
    /// The target is the whole of what a redirect carries: everything the
    /// authorization server put in the query is in it.
    ///
    /// # Errors
    ///
    /// [`LoopbackError::TimedOut`] once `budget` is spent,
    /// [`LoopbackError::Cancelled`] once `cancel` is cancelled, and
    /// [`LoopbackError::Unexpected`] for a request that is not a `GET` for the
    /// path this socket was opened for.
    async fn catch(&self, budget: Duration, cancel: &CancelToken) -> Result<String, LoopbackError>;
}

/// Binds sockets on this machine.
#[async_trait]
pub trait LoopbackOpener: Send + Sync {
    /// Binds a socket that answers one `GET` for `path` with `acknowledgement`.
    ///
    /// # Errors
    ///
    /// [`LoopbackError::Unsupported`] on a host with no sockets, and
    /// [`LoopbackError::NotOpened`] when one could not be bound.
    async fn open(&self, path: &str, acknowledgement: &str) -> Result<Box<dyn Loopback>, LoopbackError>;

    /// Binds on `port` when it is `Some`, otherwise the same as [`Self::open`].
    ///
    /// Codex login is registered against pinned loopback ports, so a native
    /// opener has to be able to ask for those rather than only an ephemeral
    /// one. Hosts that cannot choose a port keep the default, which ignores
    /// `port` and opens wherever they can.
    async fn open_at(
        &self,
        port: Option<u16>,
        path: &str,
        acknowledgement: &str,
    ) -> Result<Box<dyn Loopback>, LoopbackError> {
        let _ = port;
        self.open(path, acknowledgement).await
    }
}

/// An opener for hosts that have nowhere to listen.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoLoopback;

#[async_trait]
impl LoopbackOpener for NoLoopback {
    async fn open(&self, _path: &str, _acknowledgement: &str) -> Result<Box<dyn Loopback>, LoopbackError> {
        Err(LoopbackError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_nowhere_to_listen_says_so_rather_than_failing_obscurely() {
        let opened = futures_executor::block_on(NoLoopback.open("/callback", "done"));
        assert_eq!(opened.err(), Some(LoopbackError::Unsupported));
    }
}
