use std::collections::BTreeMap;

use trogonai_proto::agent_vault::{AgentVaultEventCase, v1alpha1};

use super::ReadModelError;

/// The variable names environment secrets hold right now: admitted and not
/// released. This is the uniqueness set the vault stream also enforces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveEnvironmentSecretNames {
    by_item: BTreeMap<String, String>,
}

impl LiveEnvironmentSecretNames {
    pub fn apply(&mut self, event: &v1alpha1::AgentVaultEvent) -> Result<(), ReadModelError> {
        match event.event.as_ref().ok_or(ReadModelError::MissingId)? {
            AgentVaultEventCase::VaultItemAdmitted(admitted) => {
                let item_id = admitted.item_id.as_option().ok_or(ReadModelError::MissingId)?;
                if let Some(name) = &admitted.variable_name {
                    self.by_item.insert(item_id.value.clone(), name.clone());
                }
            }
            AgentVaultEventCase::VaultItemReleased(released) => {
                let item_id = released.item_id.as_option().ok_or(ReadModelError::MissingId)?;
                self.by_item.remove(&item_id.value);
            }
            AgentVaultEventCase::AgentVaultOpened(_) | AgentVaultEventCase::AgentVaultClosed(_) => {}
        }
        Ok(())
    }

    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.by_item.values().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    pub fn contains(&self, name: &str) -> bool {
        self.by_item.values().any(|held| held == name)
    }
}
