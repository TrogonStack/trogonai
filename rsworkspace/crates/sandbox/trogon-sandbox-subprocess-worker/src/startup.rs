//! What `worker::run` is started with.

use tokio::sync::oneshot;

use crate::WorkspaceRegistry;
use crate::port_forward::PortForwardRegistry;

/// The registries the worker's verbs read and write.
pub struct Registries {
    pub workspaces: WorkspaceRegistry,
    pub port_forwards: PortForwardRegistry,
}

/// What the worker is started with: its registries, and the signal that tells the heartbeat gate intake is open.
pub struct Startup {
    pub registries: Registries,
    pub intake_ready: oneshot::Sender<()>,
}
