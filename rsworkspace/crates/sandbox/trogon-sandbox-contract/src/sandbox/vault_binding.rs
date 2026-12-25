use serde::{Deserialize, Serialize};

use crate::{InjectHosts, NetworkPolicy, SandboxSpecError, VaultSessionId};

/// A lease owner's runtime binding. Both fields travel only in the lease specification.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultBinding {
    pub session_id: VaultSessionId,
    pub inject_hosts: InjectHosts,
}

impl VaultBinding {
    pub(crate) fn check_policy(&self, policy: Option<&NetworkPolicy>) -> Result<(), SandboxSpecError> {
        let Some(NetworkPolicy::UserDefined {
            rules, denied_domains, ..
        }) = policy
        else {
            return Err(SandboxSpecError::VaultNeedsPolicy);
        };
        for host in self.inject_hosts.hosts() {
            if denied_domains
                .iter()
                .any(|denied| host.is_covered_by(denied.as_pattern()))
                || !rules.iter().any(|rule| host.is_covered_by(&rule.domain))
            {
                return Err(SandboxSpecError::VaultDestinationNotAllowed);
            }
        }
        Ok(())
    }
}

/// Retired lease settings are rejected even when empty. Otherwise an old client could silently lose its binding.
pub fn is_vault_binding_key(name: &str) -> bool {
    name.eq_ignore_ascii_case("TROGON_VAULT_SESSION_ID") || name.eq_ignore_ascii_case("TROGON_VAULT_INJECT_HOSTS")
}
