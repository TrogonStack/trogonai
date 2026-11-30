use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{LeaseId, Port};

pub const MAX_APPLICATION_PORTS: u16 = 16;

pub fn reserved_application_port(port: Port) -> bool {
    matches!(port.get(), 8110 | 8111)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationPorts {
    pub lease_id: LeaseId,
    pub ports: Vec<Port>,
}
