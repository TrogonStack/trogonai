use super::RouteError;

/// Command that records one durable Team direct-message routing decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteCommand {
    /// Project that owns the Team.
    pub project: String,
    /// Team whose peer direct-message policy is being set.
    pub team: String,
    /// Domain revision the caller observed before issuing this command.
    pub expected_revision: u64,
    /// Caller-stable identity so a retry of the same decision is idempotent.
    pub request_id: String,
    /// Authenticated actor the parent already verified.
    pub actor: String,
    /// `None` selects peer mesh. `Some(agent_id)` selects a single supervisor.
    ///
    /// Pair policy (lead↔worker only under a supervisor) belongs to the parent.
    pub supervisor: Option<String>,
}

/// Current direct-message routing view of one Team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteState {
    /// Monotonic domain revision. Untouched Teams start at `1`.
    pub revision: u64,
    /// `None` is peer mesh. `Some(agent_id)` is a single supervisor.
    pub supervisor: Option<String>,
}

impl RouteCommand {
    pub(super) fn validate(&self) -> Result<(), RouteError> {
        if self.expected_revision == 0
            || self.project.is_empty()
            || self.team.is_empty()
            || self.actor.trim().is_empty()
            || self.actor.len() > 1024
            || self.request_id.trim().is_empty()
            || self.request_id.len() > 256
        {
            return Err(RouteError::InvalidInput);
        }
        if let Some(supervisor) = &self.supervisor
            && (supervisor.trim().is_empty() || supervisor.len() > 1024)
        {
            return Err(RouteError::InvalidInput);
        }
        Ok(())
    }
}
