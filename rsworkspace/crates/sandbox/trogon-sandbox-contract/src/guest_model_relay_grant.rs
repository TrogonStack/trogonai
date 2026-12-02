use std::net::{Ipv4Addr, SocketAddrV4};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{DarwinGuestRelays, Digest, LeaseRequest, NetworkPolicy, TenantId};

pub const DARWIN_MODEL_RELAY_ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 8180);

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestModelRelayGrant {
    fingerprint: Digest,
}

impl GuestModelRelayGrant {
    pub fn for_tenant(tenant: &TenantId) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"trogon-sandbox/darwin-model-relay/v1\0");
        digest.update(tenant.as_str().as_bytes());
        Self {
            fingerprint: Digest::from_sha256(digest.finalize().into()),
        }
    }

    pub fn permits(&self, tenant: &TenantId, policy: &NetworkPolicy) -> bool {
        DarwinGuestRelays::from_policy(policy).is_some_and(|relays| relays.model)
            && self == &Self::for_tenant(tenant)
    }

    pub fn requested_by(request: &LeaseRequest) -> bool {
        DarwinGuestRelays::requested_by(request).is_some_and(|relays| relays.model)
    }
}
