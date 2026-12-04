//! Session-scoped persistence issuance for embedded subagent execution.
use std::rc::Rc;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, RuntimeBackend};
use trogonai_harness_types::SessionId;

/// Issues a family only for a session the embedder authorizes.
pub trait SubagentBackendFactory: std::fmt::Debug {
    /// Refuse by returning `None`; the issued backend retains authority checks.
    fn issue(&self, session: &SessionId) -> Option<Rc<dyn SubagentBackendFamily>>;
}

/// All persistence services must belong to the same authorized backend.
pub trait SubagentBackendFamily {
    /// Borrow the family's services for one runtime lifetime.
    fn backend<'a>(&'a self, start: &'a ChildSessionStart) -> RuntimeBackend<'a>;
}
