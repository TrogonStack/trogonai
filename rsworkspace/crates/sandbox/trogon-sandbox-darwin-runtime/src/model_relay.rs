use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{GuestModelRelayGrant, TenantId};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRelay {
    tenant: TenantId,
    pub(crate) host_port: NonZeroU16,
}

impl ModelRelay {
    pub fn new(tenant: TenantId, host_port: NonZeroU16) -> Self {
        Self { tenant, host_port }
    }

    pub(crate) fn grant(&self) -> GuestModelRelayGrant {
        GuestModelRelayGrant::for_tenant(&self.tenant)
    }
}
