use crate::TenantAccount;

/// The parent scope of one serialized identity registry.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct RegistryScope {
    tenant: TenantAccount,
    project: String,
}

impl RegistryScope {
    pub fn new(tenant: TenantAccount, project: impl Into<String>) -> Result<Self, RegistryScopeError> {
        let project = project.into();
        if project.is_empty() || project.len() > 256 || project.chars().any(char::is_control) {
            return Err(RegistryScopeError::Project);
        }
        Ok(Self { tenant, project })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn project(&self) -> &str {
        &self.project
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RegistryScopeError {
    #[error("custody project is empty, too long, or has control characters")]
    Project,
}
