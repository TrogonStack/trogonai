use std::collections::BTreeMap;

use trogonai_proto::agent_vault::v1alpha1;

use super::ReadModelError;
use crate::domain::{ItemId, ItemKind, ReplacementFailureReason, VaultId};
use crate::item::{CardStage, ItemLifecycle, ItemState, event_item_id, evolve as evolve_item};
use crate::vault::{VaultState, evolve as evolve_vault};

/// The item states of many streams, keyed by item id, in first-seen order.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ItemTable {
    order: Vec<String>,
    states: BTreeMap<String, ItemState>,
}

impl ItemTable {
    pub fn apply(&mut self, event: &v1alpha1::VaultItemEvent) -> Result<(), ReadModelError> {
        let raw_id = event_item_id(event).ok_or(ReadModelError::MissingId)?.value.as_str();
        let id = ItemId::parse(raw_id)
            .map_err(ReadModelError::InvalidId)?
            .as_str()
            .to_owned();
        let current = self.states.remove(&id);
        if current.is_none() {
            self.order.push(id.clone());
        }
        let next = evolve_item(current.map(Into::into).unwrap_or_default(), event)?;
        self.states.insert(id, ItemState::from(next));
        Ok(())
    }

    pub fn get(&self, item_id: &str) -> Option<&ItemState> {
        self.states.get(item_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &ItemState)> {
        self.order
            .iter()
            .filter_map(|id| self.states.get(id).map(|state| (id.as_str(), state)))
    }
}

/// One item as the list and detail pages show it. `profile_id` is the join key
/// to mutable metadata; the row carries no secret reference or processor token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRow {
    pub item_id: String,
    pub vault_id: Option<String>,
    pub kind: ItemKind,
    pub lifecycle: ItemLifecycle,
    pub profile_id: Option<String>,
    pub websites: Vec<String>,
    pub variable_name: Option<String>,
    pub label: Option<String>,
    pub usage_hint: Option<String>,
    pub card_stage: Option<CardStage>,
    pub last_four: Option<String>,
    pub expiry: Option<(u32, u32)>,
    pub secret_version: Option<u32>,
    /// Whether a card replacement is under way: tokenizing, awaiting the
    /// processor's approval, or forgetting a token it left behind.
    pub replacement_pending: bool,
    /// Why the latest replacement ended without switching the card in use.
    pub replacement_failure: Option<ReplacementFailureReason>,
}

/// Where the latest card replacement stands, as the pages show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacementStatus {
    /// No replacement was requested, or the last one switched the card.
    None,
    InProgress,
    /// The last replacement ended without switching the card; the old card is
    /// still the card in use.
    Failed(ReplacementFailureReason),
}

impl ItemRow {
    pub const fn replacement_status(&self) -> ReplacementStatus {
        match (self.replacement_failure, self.replacement_pending) {
            (Some(reason), _) => ReplacementStatus::Failed(reason),
            (None, true) => ReplacementStatus::InProgress,
            (None, false) => ReplacementStatus::None,
        }
    }

    fn from_state(item_id: &str, state: &ItemState) -> Option<Self> {
        Some(Self {
            item_id: item_id.to_string(),
            vault_id: state
                .vault_id
                .as_option()
                .and_then(|id| VaultId::parse(&id.value).ok().map(|id| id.as_str().to_owned())),
            kind: state.kind()?,
            lifecycle: state.lifecycle()?,
            profile_id: state.profile_id.as_option().map(|id| id.value.clone()),
            websites: state.websites.clone(),
            variable_name: state.variable_name.clone(),
            label: state.label.clone(),
            usage_hint: state.usage_hint.clone(),
            card_stage: state.card_stage(),
            last_four: state.last_four.clone(),
            expiry: state.expiry.as_option().map(|expiry| (expiry.month, expiry.year)),
            secret_version: state.secret_version,
            replacement_pending: state.replacement_pending(),
            replacement_failure: state.last_replacement_failure(),
        })
    }

    /// Whether the item shows in lists: active or disabled.
    pub const fn is_listed(&self) -> bool {
        matches!(self.lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled)
    }
}

/// The tab counts of the list page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ItemCounts {
    pub all: usize,
    pub logins: usize,
    pub payment_cards: usize,
    pub contacts: usize,
    pub environment_secrets: usize,
}

fn counts<'a>(rows: impl Iterator<Item = &'a ItemRow>) -> ItemCounts {
    let mut counts = ItemCounts::default();
    for row in rows.filter(|row| row.is_listed()) {
        counts.all += 1;
        match row.kind {
            ItemKind::Login => counts.logins += 1,
            ItemKind::PaymentCard => counts.payment_cards += 1,
            ItemKind::Contact => counts.contacts += 1,
            ItemKind::EnvironmentSecret => counts.environment_secrets += 1,
        }
    }
    counts
}

/// The vault's item list: every active or disabled item, with tab counts.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VaultItemList {
    table: ItemTable,
}

impl VaultItemList {
    pub fn apply(&mut self, event: &v1alpha1::VaultItemEvent) -> Result<(), ReadModelError> {
        self.table.apply(event)
    }

    pub fn rows(&self) -> Vec<ItemRow> {
        self.table
            .iter()
            .filter_map(|(id, state)| ItemRow::from_state(id, state))
            .filter(ItemRow::is_listed)
            .collect()
    }

    pub fn counts(&self) -> ItemCounts {
        let rows = self.rows();
        counts(rows.iter())
    }
}

/// One item's page.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VaultItemDetail {
    table: ItemTable,
}

impl VaultItemDetail {
    pub fn apply(&mut self, event: &v1alpha1::VaultItemEvent) -> Result<(), ReadModelError> {
        self.table.apply(event)
    }

    pub fn row(&self) -> Option<ItemRow> {
        self.table
            .iter()
            .next()
            .and_then(|(id, state)| ItemRow::from_state(id, state))
    }
}

/// The header and tab counts of one vault.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AgentVaultSummary {
    vault: VaultState,
    table: ItemTable,
}

impl AgentVaultSummary {
    pub fn apply_vault(&mut self, event: &v1alpha1::AgentVaultEvent) -> Result<(), ReadModelError> {
        let next = evolve_vault(std::mem::take(&mut self.vault).into(), event)?;
        self.vault = next.into();
        Ok(())
    }

    /// Every item event is tracked; the counts cover the vault's own items.
    pub fn apply_item(&mut self, event: &v1alpha1::VaultItemEvent) -> Result<(), ReadModelError> {
        self.table.apply(event)
    }

    pub fn is_open(&self) -> bool {
        self.vault.is_open()
    }

    pub fn counts(&self) -> ItemCounts {
        let vault_id = self.vault.vault_id();
        let rows: Vec<ItemRow> = self
            .table
            .iter()
            .filter_map(|(id, state)| ItemRow::from_state(id, state))
            .filter(|row| {
                vault_id
                    .as_ref()
                    .is_some_and(|vault_id| row.vault_id.as_deref() == Some(vault_id.as_str()))
            })
            .collect();
        counts(rows.iter())
    }
}
