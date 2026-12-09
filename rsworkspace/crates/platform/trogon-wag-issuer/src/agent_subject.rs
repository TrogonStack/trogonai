/// The agent a grant speaks for: unique under the issuer and never
/// reassigned. Rendered as a WIMSE workload identifier,
/// `wimse://{trust domain}/tenants/{tenant}/agents/{agent}`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AgentSubject {
    trust_domain: String,
    tenant: String,
    agent: String,
}

impl AgentSubject {
    pub fn new(
        trust_domain: impl Into<String>,
        tenant: impl Into<String>,
        agent: impl Into<String>,
    ) -> Result<Self, AgentSubjectError> {
        let subject = Self {
            trust_domain: trust_domain.into(),
            tenant: tenant.into(),
            agent: agent.into(),
        };
        let domain_ok = valid(&subject.trust_domain, |b| b == b'.' || b == b'-');
        let rest_ok = [&subject.tenant, &subject.agent]
            .iter()
            .all(|part| valid(part, |b| matches!(b, b'-' | b'_' | b'.')));
        if !domain_ok || !rest_ok {
            return Err(AgentSubjectError);
        }
        Ok(subject)
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub fn uri(&self) -> String {
        format!(
            "wimse://{}/tenants/{}/agents/{}",
            self.trust_domain, self.tenant, self.agent
        )
    }
}

fn valid(part: &str, extra: impl Fn(u8) -> bool) -> bool {
    !part.is_empty() && part.len() <= 128 && part.bytes().all(|b| b.is_ascii_alphanumeric() || extra(b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("agent subjects use a DNS trust domain and URL-safe tenant and agent identifiers")]
pub struct AgentSubjectError;
