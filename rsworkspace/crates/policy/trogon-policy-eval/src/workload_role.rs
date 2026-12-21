use std::fmt;

/// A platform workload role a policy subject can name (ADR#0109). A workload
/// subject covers every replica attested under the role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkloadRole {
    EgressProxy,
    Agent,
    Supervisor,
    Files,
    LlmGateway,
}

impl fmt::Display for WorkloadRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EgressProxy => f.write_str("egress-proxy"),
            Self::Agent => f.write_str("agent"),
            Self::Supervisor => f.write_str("supervisor"),
            Self::Files => f.write_str("files"),
            Self::LlmGateway => f.write_str("llm-gateway"),
        }
    }
}
