//! Where the terminal multiplexer this agent runs in (Herdr) listens.
//!
//! The request format lives in the Herdr hook component, which reaches the
//! multiplexer only through the host's pane-bound `multiplexer` channel. What
//! stays native is the part a component must never choose for itself: which
//! socket, which pane, and how long an answer is worth waiting for.

use std::path::{Path, PathBuf};

use trogonai_harness_host::env::Environment;

mod constants;
pub use constants::{OPT_OUT_VARIABLE, PANE_VARIABLE, REPLY_BUDGET, SOCKET_VARIABLE};

/// Where the multiplexer listens, and which pane the runtime is reporting about.
///
/// They are one thing: either all of it is here, or there is no multiplexer to talk to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Endpoint {
    socket_path: PathBuf,
    pane_id: String,
}

impl Endpoint {
    /// The endpoint the given values describe, or `None` when they describe none.
    ///
    /// `trogonai_herdr` is the opt-out: `0` and `false`, in any case, turn the
    /// integration off however well the other two are set.
    #[must_use]
    pub fn new(trogonai_herdr: Option<&str>, socket_path: Option<&str>, pane_id: Option<&str>) -> Option<Self> {
        if let Some(value) = trogonai_herdr
            && (value == "0" || value.eq_ignore_ascii_case("false"))
        {
            return None;
        }
        let socket_path = socket_path.filter(|path| !path.is_empty())?;
        let pane_id = pane_id.filter(|pane| !pane.is_empty())?;
        Some(Self {
            socket_path: PathBuf::from(socket_path),
            pane_id: pane_id.to_owned(),
        })
    }

    /// The endpoint the environment describes, or `None` when it describes
    /// none or the person opted out.
    #[must_use]
    pub fn from_env(environment: &dyn Environment) -> Option<Self> {
        Self::new(
            environment.var(OPT_OUT_VARIABLE).as_deref(),
            environment.var(SOCKET_VARIABLE).as_deref(),
            environment.var(PANE_VARIABLE).as_deref(),
        )
    }

    /// The socket to connect to.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// The pane every request names.
    #[must_use]
    pub fn pane_id(&self) -> &str {
        &self.pane_id
    }
}

#[cfg(test)]
mod tests;
