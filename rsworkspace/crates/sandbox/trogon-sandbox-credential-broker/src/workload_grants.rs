use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::SystemTime;

use trogon_sandbox_contract::{CredentialError, TenantId, WorkloadGrantRequest, WorkloadGrantResponse};
use trogon_wag_issuer::{AgentSubject, GrantRequest};

use crate::TenantGrantIssuer;

/// Signs Workload Authorization Grants for the agents of the tenants it holds an issuer for (ADR#0106 Decision 3).
///
/// The caller never names the agent: [`BrokerService::grant`](crate::BrokerService::grant) reads it from the request
/// subject, which NATS permissions pin to the caller's connection. The default holds no tenants and refuses every grant.
#[derive(Default)]
pub struct WorkloadGrants {
    trust_domain: String,
    issuers: BTreeMap<TenantId, Arc<dyn TenantGrantIssuer>>,
}

impl WorkloadGrants {
    /// `trust_domain` is the WIMSE trust domain every agent subject is under.
    pub fn new(trust_domain: impl Into<String>) -> Self {
        Self {
            trust_domain: trust_domain.into(),
            issuers: BTreeMap::new(),
        }
    }

    /// Signs `tenant`'s grants with `issuer`, which must have been built for that tenant.
    pub fn with_tenant(mut self, tenant: TenantId, issuer: Arc<dyn TenantGrantIssuer>) -> Self {
        self.issuers.insert(tenant, issuer);
        self
    }

    pub(crate) async fn issue(
        &self,
        tenant: &TenantId,
        agent: &str,
        request: &WorkloadGrantRequest,
        now: SystemTime,
    ) -> Result<(String, WorkloadGrantResponse), CredentialError> {
        let issuer = self.issuers.get(tenant).ok_or_else(|| CredentialError::ScopeDenied {
            message: "this tenant's agents may not get grants".to_string(),
        })?;
        let agent = AgentSubject::new(&self.trust_domain, tenant.as_str(), agent).map_err(|error| {
            CredentialError::ScopeDenied {
                message: format!("not an agent subject: {error}"),
            }
        })?;
        let grant = issuer
            .issue(
                &GrantRequest {
                    agent: &agent,
                    resource: &request.resource,
                    audience: &request.audience,
                },
                now,
            )
            .await?;
        let response = WorkloadGrantResponse {
            grant: grant.expose().to_string().into(),
            expires_at: grant.expires_at(),
        };
        Ok((agent.uri(), response))
    }
}
