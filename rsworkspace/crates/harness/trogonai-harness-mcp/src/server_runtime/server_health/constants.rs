pub(super) const NAME_ECHO_LIMIT: usize = 256;

/// What is said about a server that refused the agent's workload grant, after
/// the server is named. Signing in is no remedy, so no command is offered.
pub(crate) const WORKLOAD_GRANT_REFUSED: &str = "refused this agent's workload authorization grant. Signing in will not help: \
     the agent platform or the server's administrator has to fix it.";
