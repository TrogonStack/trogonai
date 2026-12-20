use trogonai_proto::teams::TeamScope;

use super::super::TeamError;

/// The whole stream key. Admission supplies the authenticated tenant and project.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamStreamId {
    scope: TeamScope,
    key: String,
}

impl TeamStreamId {
    pub(crate) fn parts(scope: &TeamScope) -> Result<(&str, &str, &str), TeamError> {
        let tenant = &scope.tenant_id.value;
        let project = &scope.project_id.value;
        let team = scope.team_id.value.as_deref().ok_or(TeamError::InvalidScope)?;
        if tenant.is_empty() || project.is_empty() || team.is_empty() {
            return Err(TeamError::InvalidScope);
        }
        Ok((tenant, project, team))
    }

    /// Scope retained in every event, independent of the storage adapter.
    pub fn scope(&self) -> &TeamScope {
        &self.scope
    }
}

impl TryFrom<TeamScope> for TeamStreamId {
    type Error = TeamError;

    fn try_from(scope: TeamScope) -> Result<Self, Self::Error> {
        let (tenant, project, team) = Self::parts(&scope)?;
        let key = format!(
            "team:{}:{tenant}{}:{project}{}:{team}",
            tenant.len(),
            project.len(),
            team.len()
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for TeamStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for TeamStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}
