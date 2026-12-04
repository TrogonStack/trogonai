/// The code a refused gateway request is written down under.
pub(crate) const PROVIDER_HTTP_ERROR: &str = "provider_http_error";

/// What a child's turn records when its provider failed it and recovery is over.
pub(crate) const PROVIDER_FAILED: &str = "provider_failed";

/// What a child's turn records when it could not be run to an ending.
pub(crate) const AGENT_TURN_FAILED: &str = "agent_turn_failed";

/// Says an MCP call arrived on a turn that has no MCP to reach.
///
/// It is a separate outcome from a failed walk: the walk succeeded and the answer is that this
/// child was never given a runtime, which is a configuration fact rather than something that
/// went wrong.
pub(crate) const NO_MCP_RUNTIME: &str = "this child has no MCP runtime to resolve a view against";
