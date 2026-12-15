//! What the profile says about one server, kept apart from everything that
//! reads it.
//!
//! The health row, the startup failure message and the snapshot all start from
//! these facts. Keeping them in a module that depends on nothing else in the
//! server runtime lets each of those take the whole struct without the modules
//! reaching back into one another.

use crate::contract::{ConfigScope, ConfigSource, McpTransport, WorkspaceAdmission};
use crate::health::AuthenticationState;

/// What the profile says about one server, independent of whether it is
/// connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerConfigFacts {
    /// Which surface configured it.
    pub source: ConfigSource,
    /// How long that configuration is meant to last.
    pub scope: ConfigScope,
    /// Whether the runtime cannot proceed without it.
    pub required: bool,
    /// Whether it is configured on at all.
    pub enabled: bool,
    /// How the runtime talks to it.
    pub transport: McpTransport,
    /// Whether a workspace-scoped server has been trusted to connect.
    pub workspace_admission: Option<WorkspaceAdmission>,
    /// Whether the profile carries credentials for it, in any of the three
    /// forms the configuration accepts.
    pub authentication_configured: bool,
    /// Whether its refusals are answered with a workload authorization grant
    /// rather than by someone signing in.
    pub workload_grant: bool,
}

impl Default for ServerConfigFacts {
    fn default() -> Self {
        Self {
            source: ConfigSource::default(),
            scope: ConfigScope::default(),
            required: false,
            enabled: true,
            transport: McpTransport::default(),
            workspace_admission: None,
            authentication_configured: false,
            workload_grant: false,
        }
    }
}

impl ServerConfigFacts {
    /// How far authentication has got, going by the configuration alone.
    ///
    /// This is the answer before the server has been talked to. It says
    /// credentials exist, not that they work.
    #[must_use]
    pub const fn configured_authentication_state(self) -> AuthenticationState {
        if self.authentication_configured {
            AuthenticationState::Configured
        } else {
            AuthenticationState::None
        }
    }
}
