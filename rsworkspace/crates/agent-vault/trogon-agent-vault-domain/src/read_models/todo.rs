use std::collections::BTreeMap;

use trogonai_proto::agent_vault::v1alpha1;

use super::ReadModelError;
use super::items::ItemTable;
use crate::attempt::{AttemptState, AttemptStatus, event_attempt_id, evolve as evolve_attempt};
use crate::domain::{AttemptId, ItemId, ItemKind, UseKind};
use crate::item::{CardStage, ItemLifecycle};

/// The next step a processor owes a reserved or scheduled item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemWork {
    StoreSecret,
    Tokenize,
    VerifyCard,
    Activate,
    CompleteDestruction,
    ReplaceTokenize,
    ReplaceVerify,
    ReplaceForget,
}

/// The processors' work queue: items waiting on a step, and started attempts
/// waiting on an outcome. A retry reuses the same item or attempt identity.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VaultUseTodo {
    items: ItemTable,
    order: Vec<String>,
    attempts: BTreeMap<String, AttemptState>,
}

impl VaultUseTodo {
    pub fn apply_item(&mut self, event: &v1alpha1::VaultItemEvent) -> Result<(), ReadModelError> {
        self.items.apply(event)
    }

    pub fn apply_attempt(&mut self, event: &v1alpha1::VaultUseAttemptEvent) -> Result<(), ReadModelError> {
        let raw_id = event_attempt_id(event).ok_or(ReadModelError::MissingId)?.value.as_str();
        let id = AttemptId::parse(raw_id)
            .map_err(ReadModelError::InvalidId)?
            .as_str()
            .to_owned();
        let current = self.attempts.remove(&id);
        if current.is_none() {
            self.order.push(id.clone());
        }
        let next = evolve_attempt(current.map(Into::into).unwrap_or_default(), event)?;
        self.attempts.insert(id, AttemptState::from(next));
        Ok(())
    }

    pub fn item_work(&self) -> Vec<(String, ItemWork)> {
        self.items
            .iter()
            .filter_map(|(id, state)| {
                let work = match (state.lifecycle()?, state.kind()?) {
                    (ItemLifecycle::DestructionScheduled, _) => ItemWork::CompleteDestruction,
                    (ItemLifecycle::Reserved, ItemKind::Login | ItemKind::EnvironmentSecret) => {
                        if state.secret_stored() {
                            ItemWork::Activate
                        } else {
                            ItemWork::StoreSecret
                        }
                    }
                    (ItemLifecycle::Reserved, ItemKind::PaymentCard) => match state.card_stage() {
                        None => ItemWork::Tokenize,
                        Some(CardStage::Tokenized) => ItemWork::VerifyCard,
                        Some(CardStage::Verified) => ItemWork::Activate,
                        Some(CardStage::Rejected) => return None,
                    },
                    (ItemLifecycle::Active | ItemLifecycle::Disabled, ItemKind::PaymentCard) => {
                        if state.replacement_capture_ref().is_some() {
                            ItemWork::ReplaceTokenize
                        } else if state.replacement_token_ref().is_some() {
                            ItemWork::ReplaceVerify
                        } else if state.replaced_token_ref().is_some() {
                            ItemWork::ReplaceForget
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                };
                let id = ItemId::parse(id).ok()?;
                Some((id.to_string(), work))
            })
            .collect()
    }

    /// Started attempts as `(attempt_id, item_id, use_kind)`.
    pub fn attempt_work(&self) -> Vec<(String, String, UseKind)> {
        self.order
            .iter()
            .filter_map(|id| {
                let state = self.attempts.get(id)?;
                if state.status() != Some(AttemptStatus::Started) {
                    return None;
                }
                let item_id = state.item_id.as_option()?;
                let item_id = ItemId::parse(&item_id.value).ok()?;
                let id = AttemptId::parse(id).ok()?;
                Some((id.to_string(), item_id.to_string(), state.use_kind()?))
            })
            .collect()
    }
}
