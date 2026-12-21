use trogon_sandbox_contract::Port;

use crate::naming::{ActorName, Atespace};

/// A lease this worker currently holds.
#[derive(Debug, Clone)]
pub struct ActiveLease {
    pub atespace: Atespace,
    pub actor: ActorName,
    /// Kept so `cancel` knows whether the actor may outlive the lease.
    pub named: bool,
    pub persistent: bool,
    pub exposed_port: Option<Port>,
}

impl ActiveLease {
    pub fn sandbox_id(&self) -> String {
        actor_sandbox_id(&self.atespace, &self.actor)
    }
}

/// The sandbox id the broker knows an actor by: its atespace and name.
pub(crate) fn actor_sandbox_id(atespace: &Atespace, actor: &ActorName) -> String {
    format!("{}/{}", atespace.as_str(), actor.as_str())
}

/// The atespace and actor name an [`actor_sandbox_id`] names.
pub(crate) fn split_actor_sandbox_id(sandbox_id: &str) -> Option<(&str, &str)> {
    sandbox_id.split_once('/')
}
