/// Identifies this reporter to Herdr, outside the `herdr:` prefix Herdr keeps
/// for its own integrations.
pub(crate) const SOURCE: &str = "custom:trogonai";

/// The name the pane shows for this agent.
pub(crate) const AGENT_NAME: &str = "trogonai";

/// The command Herdr runs, from the pane's `PATH`, to reopen a session after
/// a Herdr restart.
pub(crate) const RESUME_COMMAND: &str = "trogonai";
