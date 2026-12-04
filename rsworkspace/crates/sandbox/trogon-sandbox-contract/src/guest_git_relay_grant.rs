use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{Digest, TenantId};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuestGitRelayGrant {
    fingerprint: Digest,
}

impl GuestGitRelayGrant {
    pub fn for_tenant(tenant: &TenantId) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"trogon-sandbox/darwin-git-relay-grant/v1\0");
        digest.update(tenant.as_str().as_bytes());
        Self {
            fingerprint: Digest::from_sha256(digest.finalize().into()),
        }
    }

    pub fn permits(&self, tenant: &TenantId) -> bool {
        self == &Self::for_tenant(tenant)
    }
}
