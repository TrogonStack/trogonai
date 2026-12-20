//! The in-process read side: the domain's pure folds, fed with every event the
//! service appends, and the work queue the processors poll.
//!
//! It holds no secret value, secret reference, processor token, PAN or CVV,
//! because the events it folds never carried one. On JetStream it is rebuilt
//! from the events stream by [`crate::tail`]; on an in-memory store the
//! service folds what its own commands append.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use std::time::Instant;

use trogon_agent_vault_domain::read_models::{
    AgentVaultSummary, ItemRow, ReadModelError, VaultItemDetail, VaultItemList, VaultUseAttemptView, VaultUseGrantList,
    VaultUseTodo,
};
use trogonai_proto::agent_vault::{AgentVaultEventCase, VaultItemEventCase, v1alpha1};

/// What one vault's read models hold.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct VaultViews {
    pub summary: AgentVaultSummary,
    pub items: VaultItemList,
    pub grants: VaultUseGrantList,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct AttemptEntry {
    pub vault_id: String,
    pub agent_id: String,
    pub view: VaultUseAttemptView,
}

#[derive(Default)]
pub(crate) struct Projection {
    vaults: BTreeMap<String, VaultViews>,
    details: BTreeMap<String, VaultItemDetail>,
    item_vault: BTreeMap<String, String>,
    attempts: BTreeMap<String, AttemptEntry>,
    todo: VaultUseTodo,
    pending_admissions: BTreeMap<String, (String, Instant)>,
    stalled: BTreeMap<String, Instant>,
    grant_vault: BTreeMap<String, String>,
    attempt_owner: BTreeMap<String, (String, String)>,
}

/// The persisted form of a projection, borrowed for writing. Instants cannot
/// be written, so an admission is saved without its age and restarts its
/// grace period when read back; the stalled-write timers start over.
#[derive(Serialize)]
pub(crate) struct DocumentRef<'a> {
    vaults: &'a BTreeMap<String, VaultViews>,
    details: &'a BTreeMap<String, VaultItemDetail>,
    item_vault: &'a BTreeMap<String, String>,
    attempts: &'a BTreeMap<String, AttemptEntry>,
    todo: &'a VaultUseTodo,
    pending_admissions: BTreeMap<&'a str, &'a str>,
    grant_vault: &'a BTreeMap<String, String>,
    attempt_owner: &'a BTreeMap<String, (String, String)>,
}

/// The persisted form of a projection, read back.
#[derive(Deserialize)]
pub(crate) struct Document {
    vaults: BTreeMap<String, VaultViews>,
    details: BTreeMap<String, VaultItemDetail>,
    item_vault: BTreeMap<String, String>,
    attempts: BTreeMap<String, AttemptEntry>,
    todo: VaultUseTodo,
    pending_admissions: BTreeMap<String, String>,
    grant_vault: BTreeMap<String, String>,
    attempt_owner: BTreeMap<String, (String, String)>,
}

impl From<Document> for Projection {
    fn from(doc: Document) -> Self {
        let now = Instant::now();
        Self {
            vaults: doc.vaults,
            details: doc.details,
            item_vault: doc.item_vault,
            attempts: doc.attempts,
            todo: doc.todo,
            pending_admissions: doc
                .pending_admissions
                .into_iter()
                .map(|(item, vault)| (item, (vault, now)))
                .collect(),
            stalled: BTreeMap::new(),
            grant_vault: doc.grant_vault,
            attempt_owner: doc.attempt_owner,
        }
    }
}

impl Projection {
    pub fn document(&self) -> DocumentRef<'_> {
        DocumentRef {
            vaults: &self.vaults,
            details: &self.details,
            item_vault: &self.item_vault,
            attempts: &self.attempts,
            todo: &self.todo,
            pending_admissions: self
                .pending_admissions
                .iter()
                .map(|(item, (vault, _))| (item.as_str(), vault.as_str()))
                .collect(),
            grant_vault: &self.grant_vault,
            attempt_owner: &self.attempt_owner,
        }
    }

    pub fn vault(&self, vault_id: &str) -> Option<&VaultViews> {
        self.vaults.get(vault_id)
    }

    pub fn item_row(&self, item_id: &str) -> Option<ItemRow> {
        self.details.get(item_id).and_then(VaultItemDetail::row)
    }

    pub fn item_vault(&self, item_id: &str) -> Option<&String> {
        self.item_vault.get(item_id)
    }

    pub fn attempt(&self, attempt_id: &str) -> Option<&AttemptEntry> {
        self.attempts.get(attempt_id)
    }

    /// Notes the vault a grant belongs to; only its first event names it.
    pub fn remember_grant(&mut self, grant_id: &str, vault_id: &str) {
        self.grant_vault.insert(grant_id.to_owned(), vault_id.to_owned());
    }

    pub fn grant_vault(&self, grant_id: &str) -> Option<&str> {
        self.grant_vault.get(grant_id).map(String::as_str)
    }

    /// Notes the vault and agent of an attempt; only its first event names them.
    pub fn remember_attempt(&mut self, attempt_id: &str, vault_id: &str, agent_id: &str) {
        self.attempt_owner
            .insert(attempt_id.to_owned(), (vault_id.to_owned(), agent_id.to_owned()));
    }

    pub fn attempt_owner(&self, attempt_id: &str) -> Option<(String, String)> {
        self.attempt_owner.get(attempt_id).cloned()
    }

    pub fn todo(&self) -> &VaultUseTodo {
        &self.todo
    }

    pub fn apply_vault(&mut self, vault_id: &str, events: &[v1alpha1::AgentVaultEvent]) -> Result<(), ReadModelError> {
        for event in events {
            let views = self.vaults.entry(vault_id.to_owned()).or_default();
            views.summary.apply_vault(event)?;
            match event.event.as_ref() {
                Some(AgentVaultEventCase::VaultItemAdmitted(admitted)) => {
                    if let Some(item) = admitted.item_id.as_option() {
                        self.pending_admissions
                            .insert(item.value.clone(), (vault_id.to_owned(), Instant::now()));
                    }
                }
                Some(AgentVaultEventCase::VaultItemReleased(released)) => {
                    if let Some(item) = released.item_id.as_option() {
                        self.pending_admissions.remove(&item.value);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn apply_items(&mut self, events: &[v1alpha1::VaultItemEvent]) -> Result<(), ReadModelError> {
        for event in events {
            let item_id = trogon_agent_vault_domain::item::event_item_id(event)
                .ok_or(ReadModelError::MissingId)?
                .value
                .clone();
            if let Some(vault_id) = reserved_vault(event) {
                self.item_vault.insert(item_id.clone(), vault_id);
            }
            self.pending_admissions.remove(&item_id);
            self.todo.apply_item(event)?;
            self.details.entry(item_id.clone()).or_default().apply(event)?;
            if let Some(vault_id) = self.item_vault.get(&item_id).cloned() {
                let views = self.vaults.entry(vault_id).or_default();
                views.summary.apply_item(event)?;
                views.items.apply(event)?;
            }
        }
        Ok(())
    }

    pub fn apply_grants(
        &mut self,
        vault_id: &str,
        events: &[v1alpha1::VaultUseGrantEvent],
    ) -> Result<(), ReadModelError> {
        for event in events {
            self.vaults
                .entry(vault_id.to_owned())
                .or_default()
                .grants
                .apply(event)?;
        }
        Ok(())
    }

    pub fn apply_attempts(
        &mut self,
        vault_id: &str,
        agent_id: &str,
        events: &[v1alpha1::VaultUseAttemptEvent],
    ) -> Result<(), ReadModelError> {
        for event in events {
            let attempt_id = trogon_agent_vault_domain::attempt::event_attempt_id(event)
                .ok_or(ReadModelError::MissingId)?
                .value
                .clone();
            self.todo.apply_attempt(event)?;
            let entry = self.attempts.entry(attempt_id).or_insert_with(|| AttemptEntry {
                vault_id: vault_id.to_owned(),
                agent_id: agent_id.to_owned(),
                view: VaultUseAttemptView::default(),
            });
            entry.view.apply(event)?;
        }
        Ok(())
    }

    /// Admissions whose item stream never got a reserve event, older than `grace`.
    pub fn stale_admissions(&self, grace: std::time::Duration) -> Vec<(String, String)> {
        self.pending_admissions
            .iter()
            .filter(|(_, (_, since))| since.elapsed() >= grace)
            .map(|(item, (vault, _))| (vault.clone(), item.clone()))
            .collect()
    }

    /// Notes that `key` is still waiting and returns how long it has.
    pub fn stalled_for(&mut self, key: &str) -> std::time::Duration {
        self.stalled
            .entry(key.to_owned())
            .or_insert_with(Instant::now)
            .elapsed()
    }

    pub fn clear_stalled(&mut self, key: &str) {
        self.stalled.remove(key);
    }
}

fn reserved_vault(event: &v1alpha1::VaultItemEvent) -> Option<String> {
    use VaultItemEventCase as Case;
    let vault = match event.event.as_ref()? {
        Case::LoginReserved(e) => e.vault_id.as_option(),
        Case::PaymentCardReserved(e) => e.vault_id.as_option(),
        Case::ContactReserved(e) => e.vault_id.as_option(),
        Case::EnvironmentSecretReserved(e) => e.vault_id.as_option(),
        _ => None,
    }?;
    Some(vault.value.clone())
}
