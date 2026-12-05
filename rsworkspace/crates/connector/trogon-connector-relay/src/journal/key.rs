use sha2::{Digest as _, Sha256};

/// Namespace for stable acceptance/completion audit event identities.
pub const AUDIT_EVENT_NAMESPACE: &str = "connection-proxy-audit-v1";

/// The audit fact whose stable identity is derived from a journal key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayAuditEvent {
    Acceptance,
    Completion,
}

impl RelayAuditEvent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Acceptance => "acceptance",
            Self::Completion => "completion",
        }
    }
}

/// Stable identity of one relay invocation journal.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct RelayInvocationKey {
    tenant: String,
    grant_project: String,
    grant: String,
    invocation: String,
}

impl RelayInvocationKey {
    pub fn new(
        tenant: impl Into<String>,
        grant_project: impl Into<String>,
        grant: impl Into<String>,
        invocation: impl Into<String>,
    ) -> Result<Self, RelayInvocationKeyError> {
        let tenant = tenant.into();
        let grant_project = grant_project.into();
        let grant = grant.into();
        let invocation = invocation.into();
        if tenant.is_empty() || grant_project.is_empty() || grant.is_empty() || invocation.is_empty() {
            return Err(RelayInvocationKeyError::Empty);
        }
        Ok(Self {
            tenant,
            grant_project,
            grant,
            invocation,
        })
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn grant(&self) -> &str {
        &self.grant
    }

    pub fn grant_project(&self) -> &str {
        &self.grant_project
    }

    pub fn invocation(&self) -> &str {
        &self.invocation
    }

    /// A subject-safe stream id. The raw identifiers are not placed on a
    /// subject, and the digest is stable across replicas.
    pub fn stream_id(&self) -> String {
        let mut hasher = Sha256::new();
        for field in [
            "trogon/connector-relay/journal/v1",
            &self.tenant,
            &self.grant_project,
            &self.grant,
            &self.invocation,
        ] {
            append_lp(&mut hasher, field);
        }
        hex::encode(hasher.finalize())
    }

    /// Stable audit identity for one acceptance/completion fact.
    ///
    /// The construction is scoped to the complete journal key so identical
    /// invocation ids under different tenants, projects or grants cannot
    /// share an audit identity.
    pub fn audit_event_id(&self, event: RelayAuditEvent) -> String {
        let mut hasher = Sha256::new();
        for field in [
            AUDIT_EVENT_NAMESPACE,
            &self.tenant,
            &self.grant_project,
            &self.grant,
            &self.invocation,
            event.as_str(),
        ] {
            append_lp(&mut hasher, field);
        }
        format!("{AUDIT_EVENT_NAMESPACE}/{}", hex::encode(hasher.finalize()))
    }

    pub fn acceptance_event_id(&self) -> String {
        self.audit_event_id(RelayAuditEvent::Acceptance)
    }

    pub fn completion_event_id(&self) -> String {
        self.audit_event_id(RelayAuditEvent::Completion)
    }
}

fn append_lp(hasher: &mut Sha256, field: &str) {
    let bytes = field.as_bytes();
    hasher.update((bytes.len() as u32).to_be_bytes());
    hasher.update(bytes);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RelayInvocationKeyError {
    #[error("tenant, grant project, grant and invocation are required")]
    Empty,
}
