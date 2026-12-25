use std::collections::BTreeMap;

use trogonai_proto::agent_vault::v1alpha1;

use super::ReadModelError;
use crate::domain::{GrantId, ItemId, UseKind};
use crate::grant::{GrantState, event_grant_id, evolve as evolve_grant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantRow {
    pub grant_id: String,
    pub item_id: String,
    pub agent_id: String,
    pub use_kind: UseKind,
    pub live: bool,
}

/// Who may use which item, and who no longer may.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VaultUseGrantList {
    order: Vec<String>,
    states: BTreeMap<String, GrantState>,
}

impl VaultUseGrantList {
    pub fn apply(&mut self, event: &v1alpha1::VaultUseGrantEvent) -> Result<(), ReadModelError> {
        let raw_id = event_grant_id(event).ok_or(ReadModelError::MissingId)?.value.as_str();
        let id = GrantId::parse(raw_id)
            .map_err(ReadModelError::InvalidId)?
            .as_str()
            .to_owned();
        let current = self.states.remove(&id);
        if current.is_none() {
            self.order.push(id.clone());
        }
        let next = evolve_grant(current.map(Into::into).unwrap_or_default(), event)?;
        self.states.insert(id, GrantState::from(next));
        Ok(())
    }

    pub fn rows(&self) -> Vec<GrantRow> {
        self.order
            .iter()
            .filter_map(|id| {
                let state = self.states.get(id)?;
                Some(GrantRow {
                    grant_id: id.clone(),
                    item_id: state
                        .item_id
                        .as_option()
                        .and_then(|id| ItemId::parse(&id.value).ok().map(|id| id.as_str().to_owned()))?,
                    agent_id: state.agent_id.as_option()?.value.clone(),
                    use_kind: state.use_kind()?,
                    live: state.is_live(),
                })
            })
            .collect()
    }

    pub fn live(&self) -> Vec<GrantRow> {
        self.rows().into_iter().filter(|row| row.live).collect()
    }

    pub fn for_item(&self, item_id: &str) -> Vec<GrantRow> {
        self.rows().into_iter().filter(|row| row.item_id == item_id).collect()
    }
}
