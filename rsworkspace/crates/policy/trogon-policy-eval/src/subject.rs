use std::fmt;

use crate::agent_id::AgentId;
use crate::node_id::NodeId;
use crate::workload_role::WorkloadRole;

/// What a binding attaches to: one Agent, one hierarchy node so that every
/// Agent placed at or below it is covered, or one platform workload role
/// (ADR#0071 Decision 1, ADR#0109).
///
/// A subject is an exact identity. There is no pattern arm and there never
/// will be: a relabel must not move authority onto a different Agent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subject {
    /// One Agent.
    Agent(AgentId),
    /// One hierarchy node.
    Node(NodeId),
    /// Every replica of one platform workload role.
    Workload(WorkloadRole),
}

impl From<AgentId> for Subject {
    fn from(value: AgentId) -> Self {
        Self::Agent(value)
    }
}

impl From<NodeId> for Subject {
    fn from(value: NodeId) -> Self {
        Self::Node(value)
    }
}

impl From<WorkloadRole> for Subject {
    fn from(value: WorkloadRole) -> Self {
        Self::Workload(value)
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent(id) => write!(f, "agent {id}"),
            Self::Node(id) => write!(f, "node {id}"),
            Self::Workload(role) => write!(f, "workload {role}"),
        }
    }
}
