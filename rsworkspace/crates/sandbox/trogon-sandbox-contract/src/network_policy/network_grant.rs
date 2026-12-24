use std::fmt;

use crate::{AllowRange, DomainPattern, NetworkPolicy};

/// Egress a [`NetworkPolicy`](crate::NetworkPolicy) lets through with no inspection or per-connection decision, so
/// it shows only in the list of grants a lease or command starts with.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum NetworkGrant {
    /// Every destination.
    Everything,
    /// Connections to `domain` pass through.
    PassThrough { domain: DomainPattern },
    /// Connections to an address range, allowed by address and not by name.
    AddressRange { range: AllowRange },
    /// Opaque tunnels are let through.
    OpaqueTunnels,
}

impl NetworkGrant {
    /// The grants of `policy`, or every destination when there is none, as a provider applies no policy then.
    pub fn of(policy: Option<&NetworkPolicy>) -> Vec<Self> {
        policy.map_or_else(|| vec![Self::Everything], NetworkPolicy::grants)
    }
}

impl fmt::Display for NetworkGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Everything => formatter.write_str("network: every destination"),
            Self::PassThrough { domain } => write!(formatter, "network: {domain} passes through uninspected"),
            Self::AddressRange { range } => write!(formatter, "network: {range} allowed by address"),
            Self::OpaqueTunnels => formatter.write_str("network: opaque tunnels pass through uninspected"),
        }
    }
}
