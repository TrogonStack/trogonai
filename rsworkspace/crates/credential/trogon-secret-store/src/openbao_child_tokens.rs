use std::collections::BTreeMap;

use serde::Serialize;
use trogon_credential_domain::AuditCorrelationId;

use super::constants::{CHILD_TOKEN_TTL, CORRELATION_ID_METADATA_KEY};
use super::{OpenBaoPolicyName, OpenBaoTokenRole};

/// How one narrow operation gets its own short-lived OpenBao token.
///
/// The child is minted through `role` carrying only `policy`, the one fixed
/// policy over the paths that operation may touch, per ADR#0023 Decision 3.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenBaoChildTokens {
    role: OpenBaoTokenRole,
    policy: OpenBaoPolicyName,
}

impl OpenBaoChildTokens {
    pub fn new(role: OpenBaoTokenRole, policy: OpenBaoPolicyName) -> Self {
        Self { role, policy }
    }

    pub fn role(&self) -> &OpenBaoTokenRole {
        &self.role
    }

    pub fn policy(&self) -> &OpenBaoPolicyName {
        &self.policy
    }
}

#[derive(Serialize)]
pub(crate) struct OpenBaoChildTokenRequest<'a> {
    policies: [&'a str; 1],
    no_default_policy: bool,
    ttl: String,
    num_uses: u32,
    renewable: bool,
    display_name: &'static str,
    meta: BTreeMap<&'static str, &'a str>,
}

impl<'a> OpenBaoChildTokenRequest<'a> {
    pub(crate) fn new(
        child_tokens: &'a OpenBaoChildTokens,
        correlation_id: &'a AuditCorrelationId,
        num_uses: u32,
        display_name: &'static str,
    ) -> Self {
        Self {
            policies: [child_tokens.policy().as_str()],
            no_default_policy: true,
            ttl: format!("{}s", CHILD_TOKEN_TTL.as_secs()),
            num_uses,
            renewable: false,
            display_name,
            meta: BTreeMap::from([(CORRELATION_ID_METADATA_KEY, correlation_id.as_str())]),
        }
    }
}
