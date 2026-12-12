use std::num::NonZeroU64;
use std::str::FromStr;

use trogon_workload_registration::ScopeName;

/// One registration scope whose agents may get grants, written `tenant/project@recovery-fence`: the scope and fence the
/// registration producer publishes under (ADR#0098). Its trust domain is the broker's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantRegistration {
    tenant: String,
    project: String,
    recovery_fence: NonZeroU64,
}

impl GrantRegistration {
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn recovery_fence(&self) -> NonZeroU64 {
        self.recovery_fence
    }
}

/// A grant registration not written `tenant/project@recovery-fence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected tenant/project@recovery-fence with a recovery fence of 1 or more")]
pub struct GrantRegistrationError;

impl FromStr for GrantRegistration {
    type Err = GrantRegistrationError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (scope, fence) = value.trim().rsplit_once('@').ok_or(GrantRegistrationError)?;
        let (tenant, project) = scope.split_once('/').ok_or(GrantRegistrationError)?;
        if ScopeName::new(tenant).is_err() || ScopeName::new(project).is_err() {
            return Err(GrantRegistrationError);
        }
        Ok(Self {
            tenant: tenant.to_owned(),
            project: project.to_owned(),
            recovery_fence: fence.parse().map_err(|_| GrantRegistrationError)?,
        })
    }
}
