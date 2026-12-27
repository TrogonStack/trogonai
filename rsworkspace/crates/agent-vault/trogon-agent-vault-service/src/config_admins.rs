//! Project administrators from configuration, for local development.
//!
//! The service reads administrators live from the project membership bucket
//! ([`crate::kv_project_administration`]). This fixed list is used only when
//! `--static-project-admins` asks for it: it never changes while the process
//! runs, so a removed administrator stays one until restart.

use std::collections::{BTreeMap, BTreeSet};

use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{PrincipalId, ProjectId};

use crate::ports::{PortError, ProjectAdministration};

/// A fixed map of project id to administrator principals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigProjectAdministration {
    administrators: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("administrator entry `{0}` is not `project=principal`")]
pub struct AdministratorEntryError(String);

impl ConfigProjectAdministration {
    /// Parses `project=principal` entries, such as `--project-admin p1=alice`.
    pub fn from_entries<I, S>(entries: I) -> Result<Self, AdministratorEntryError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut administrators: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for entry in entries {
            let entry = entry.as_ref();
            let (project, principal) = entry
                .split_once('=')
                .filter(|(project, principal)| !project.trim().is_empty() && !principal.trim().is_empty())
                .ok_or_else(|| AdministratorEntryError(entry.to_owned()))?;
            administrators
                .entry(project.trim().to_owned())
                .or_default()
                .insert(principal.trim().to_owned());
        }
        Ok(Self { administrators })
    }
}

impl ProjectAdministration for ConfigProjectAdministration {
    fn is_administrator<'a>(
        &'a self,
        project_id: &'a ProjectId,
        principal: &'a PrincipalId,
    ) -> BoxFuture<'a, Result<bool, PortError>> {
        async move {
            Ok(self
                .administrators
                .get(project_id.as_str())
                .is_some_and(|set| set.contains(principal.as_str())))
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_named_principals_administer_their_project() {
        let admins = ConfigProjectAdministration::from_entries(["p1=alice", "p1=bob", "p2=carol"]).unwrap();
        let p1 = ProjectId::parse("p1").unwrap();
        let alice = PrincipalId::parse("alice").unwrap();
        let carol = PrincipalId::parse("carol").unwrap();
        assert!(admins.is_administrator(&p1, &alice).await.unwrap());
        assert!(!admins.is_administrator(&p1, &carol).await.unwrap());
    }

    #[test]
    fn a_malformed_entry_is_refused() {
        assert!(ConfigProjectAdministration::from_entries(["p1"]).is_err());
        assert!(ConfigProjectAdministration::from_entries(["=alice"]).is_err());
    }
}
