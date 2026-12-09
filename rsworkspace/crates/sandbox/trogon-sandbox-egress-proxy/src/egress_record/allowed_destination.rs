use std::net::IpAddr;

use trogon_sandbox_contract::EgressAllowance;

use crate::connect_target::ConnectTarget;
use crate::resolve::VettedAddr;

/// Where an allowed connection goes and what let it through.
#[derive(Debug, Clone)]
pub(crate) struct AllowedDestination {
    pub(crate) host: Option<String>,
    pub(crate) port: u16,
    pub(crate) dest_ip: Option<IpAddr>,
    pub(crate) allowed_by: EgressAllowance,
}

impl AllowedDestination {
    /// The destination of an explicit proxy connection admitted to `target`.
    pub(crate) fn admitted(target: &ConnectTarget, dest: &VettedAddr, allowed_by: EgressAllowance) -> Self {
        Self {
            host: Some(target.host().to_string()),
            port: target.port().get(),
            dest_ip: dest.reported_ip(),
            allowed_by,
        }
    }
}
