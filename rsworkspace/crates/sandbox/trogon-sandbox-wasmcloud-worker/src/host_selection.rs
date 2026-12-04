use std::fmt;

/// Which washlet a worker places workloads on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostSelection {
    /// The host with exactly this id.
    Pinned(String),
    /// The host most recently heard from in this host group (`wash host --host-group`).
    Group(String),
}

impl fmt::Display for HostSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pinned(id) => write!(f, "host {id}"),
            Self::Group(group) => write!(f, "host group {group}"),
        }
    }
}
