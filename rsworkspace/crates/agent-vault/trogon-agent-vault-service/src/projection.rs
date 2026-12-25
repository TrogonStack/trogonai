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

use trogon_agent_vault_domain::domain::{AttemptId, GrantId, ItemId, UseKind, VaultId};
use trogon_agent_vault_domain::read_models::{
    AgentVaultSummary, AttemptOutcome, ItemRow, ReadModelError, VaultItemDetail, VaultItemList, VaultUseAttemptView,
    VaultUseGrantList, VaultUseTodo,
};
use trogon_decider::EventType;
use trogonai_proto::agent_vault::{
    AgentVaultEventCase, VaultItemEventCase, VaultUseAttemptEventCase, VaultUseGrantEventCase, v1alpha1,
};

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
    /// Milliseconds since the Unix epoch of the first and the latest fact.
    pub started_at: i64,
    pub updated_at: i64,
}

/// When a vault or an item was first and last written, in milliseconds since
/// the Unix epoch. The time is the store's record time of the event.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct Stamp {
    pub created_at: i64,
    pub updated_at: i64,
}

impl Stamp {
    fn touch(stamps: &mut BTreeMap<String, Stamp>, key: &str, at: i64) {
        stamps
            .entry(key.to_owned())
            .and_modify(|stamp| stamp.updated_at = at)
            .or_insert(Stamp {
                created_at: at,
                updated_at: at,
            });
    }
}

/// When a grant was last granted and, if it was revoked since, when.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct GrantStamp {
    pub granted_at: i64,
    pub revoked_at: Option<i64>,
}

/// One fact of a vault, as the history lists it. It holds ids and enum names
/// the events carry, never a label, a secret or a token.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct HistoryRecord {
    pub at: i64,
    pub stream: String,
    pub kind: String,
    pub item_id: Option<String>,
    pub grant_id: Option<String>,
    pub attempt_id: Option<String>,
    pub agent_id: Option<String>,
    pub use_kind: Option<String>,
    pub reason: Option<String>,
    /// The origin an attempt's start named.
    pub origin: Option<String>,
    /// Whether an attempt's start asked the worker to submit the form.
    pub submit: bool,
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
    vault_stamps: BTreeMap<String, Stamp>,
    item_stamps: BTreeMap<String, Stamp>,
    grant_stamps: BTreeMap<String, GrantStamp>,
    history: BTreeMap<String, Vec<HistoryRecord>>,
}

pub(crate) fn raw_item_id(raw: &str) -> Result<String, ReadModelError> {
    Ok(ItemId::parse(raw)?.as_str().to_owned())
}

pub(crate) fn raw_vault_id(raw: &str) -> Result<String, ReadModelError> {
    Ok(VaultId::parse(raw)?.as_str().to_owned())
}

pub(crate) fn raw_grant_id(raw: &str) -> Result<String, ReadModelError> {
    Ok(GrantId::parse(raw)?.as_str().to_owned())
}

pub(crate) fn raw_attempt_id(raw: &str) -> Result<String, ReadModelError> {
    Ok(AttemptId::parse(raw)?.as_str().to_owned())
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
    vault_stamps: &'a BTreeMap<String, Stamp>,
    item_stamps: &'a BTreeMap<String, Stamp>,
    grant_stamps: &'a BTreeMap<String, GrantStamp>,
    history: &'a BTreeMap<String, Vec<HistoryRecord>>,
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
    vault_stamps: BTreeMap<String, Stamp>,
    item_stamps: BTreeMap<String, Stamp>,
    grant_stamps: BTreeMap<String, GrantStamp>,
    history: BTreeMap<String, Vec<HistoryRecord>>,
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
            vault_stamps: doc.vault_stamps,
            item_stamps: doc.item_stamps,
            grant_stamps: doc.grant_stamps,
            history: doc.history,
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
            vault_stamps: &self.vault_stamps,
            item_stamps: &self.item_stamps,
            grant_stamps: &self.grant_stamps,
            history: &self.history,
        }
    }

    pub fn vault_stamp(&self, vault_id: &str) -> Option<Stamp> {
        self.vault_stamps.get(vault_id).copied()
    }

    pub fn item_stamp(&self, item_id: &str) -> Option<Stamp> {
        self.item_stamps.get(item_id).copied()
    }

    pub fn grant_stamp(&self, grant_id: &str) -> Option<GrantStamp> {
        self.grant_stamps.get(grant_id).copied()
    }

    /// The attempts on `vault_id`'s items, oldest first.
    pub fn attempts_of<'a>(&'a self, vault_id: &'a str) -> impl Iterator<Item = (&'a String, &'a AttemptEntry)> {
        self.attempts
            .iter()
            .filter(move |(_, entry)| entry.vault_id == vault_id)
    }

    /// Up to `size` facts older than position `before` (the newest when
    /// `None`), newest first, with the token of the next page if any remain.
    pub fn history_page(
        &self,
        vault_id: &str,
        size: usize,
        before: Option<usize>,
    ) -> (Vec<(usize, &HistoryRecord)>, Option<usize>) {
        let all = self.history.get(vault_id).map(Vec::as_slice).unwrap_or_default();
        let end = before.unwrap_or(all.len()).min(all.len());
        let start = end.saturating_sub(size);
        let page: Vec<_> = all[start..end]
            .iter()
            .enumerate()
            .map(|(i, r)| (start + i, r))
            .rev()
            .collect();
        (page, (start > 0).then_some(start))
    }

    fn record(&mut self, vault_id: &str, record: HistoryRecord) {
        Stamp::touch(&mut self.vault_stamps, vault_id, record.at);
        self.history.entry(vault_id.to_owned()).or_default().push(record);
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

    /// `at` is when the store recorded the events, in milliseconds since the
    /// Unix epoch.
    pub fn apply_vault(
        &mut self,
        vault_id: &str,
        events: &[v1alpha1::AgentVaultEvent],
        at: i64,
    ) -> Result<(), ReadModelError> {
        for event in events {
            let views = self.vaults.entry(vault_id.to_owned()).or_default();
            views.summary.apply_vault(event)?;
            let mut record = history_record(at, "vault", event.event_type());
            match event.event.as_ref() {
                Some(AgentVaultEventCase::VaultItemAdmitted(admitted)) => {
                    if let Some(item) = admitted.item_id.as_option() {
                        let item_id = raw_item_id(&item.value)?;
                        record.item_id = Some(item_id.clone());
                        self.pending_admissions
                            .insert(item_id, (vault_id.to_owned(), Instant::now()));
                    }
                }
                Some(AgentVaultEventCase::VaultItemReleased(released)) => {
                    if let Some(item) = released.item_id.as_option() {
                        let item_id = raw_item_id(&item.value)?;
                        record.item_id = Some(item_id.clone());
                        self.pending_admissions.remove(&item_id);
                    }
                }
                _ => {}
            }
            self.record(vault_id, record);
        }
        Ok(())
    }

    pub fn apply_items(&mut self, events: &[v1alpha1::VaultItemEvent], at: i64) -> Result<(), ReadModelError> {
        for event in events {
            let item_id = raw_item_id(
                &trogon_agent_vault_domain::item::event_item_id(event)
                    .ok_or(ReadModelError::MissingId)?
                    .value,
            )?;
            if let Some(vault_id) = reserved_vault(event)? {
                self.item_vault.insert(item_id.clone(), vault_id);
            }
            self.pending_admissions.remove(&item_id);
            self.todo.apply_item(event)?;
            self.details.entry(item_id.clone()).or_default().apply(event)?;
            // A claim is bookkeeping for the processors, not a fact about the item.
            let claim = matches!(event.event, Some(VaultItemEventCase::PaymentCardEffectDispatched(_)));
            if !claim {
                Stamp::touch(&mut self.item_stamps, &item_id, at);
            }
            if let Some(vault_id) = self.item_vault.get(&item_id).cloned() {
                let views = self.vaults.entry(vault_id.clone()).or_default();
                views.summary.apply_item(event)?;
                views.items.apply(event)?;
                if !claim {
                    let mut record = history_record(at, "item", event.event_type());
                    record.item_id = Some(item_id);
                    self.record(&vault_id, record);
                }
            }
        }
        Ok(())
    }

    pub fn apply_grants(
        &mut self,
        vault_id: &str,
        events: &[v1alpha1::VaultUseGrantEvent],
        at: i64,
    ) -> Result<(), ReadModelError> {
        for event in events {
            self.vaults
                .entry(vault_id.to_owned())
                .or_default()
                .grants
                .apply(event)?;
            let grant_id = raw_grant_id(
                &trogon_agent_vault_domain::grant::event_grant_id(event)
                    .ok_or(ReadModelError::MissingId)?
                    .value,
            )?;
            let mut record = history_record(at, "grant", event.event_type());
            record.grant_id = Some(grant_id.clone());
            match event.event.as_ref() {
                Some(VaultUseGrantEventCase::VaultUseGranted(granted)) => {
                    record.item_id = granted
                        .item_id
                        .as_option()
                        .map(|id| raw_item_id(&id.value))
                        .transpose()?;
                    record.agent_id = granted.agent_id.as_option().map(|id| id.value.clone());
                    record.use_kind = UseKind::try_from(&granted.use_kind)
                        .ok()
                        .map(|kind| kind.as_str().to_owned());
                    self.grant_stamps.insert(
                        grant_id,
                        GrantStamp {
                            granted_at: at,
                            revoked_at: None,
                        },
                    );
                }
                Some(VaultUseGrantEventCase::VaultUseGrantRevoked(_)) => {
                    if let Some(stamp) = self.grant_stamps.get_mut(&grant_id) {
                        stamp.revoked_at = Some(at);
                    }
                }
                None => {}
            }
            self.record(vault_id, record);
        }
        Ok(())
    }

    pub fn apply_attempts(
        &mut self,
        vault_id: &str,
        agent_id: &str,
        events: &[v1alpha1::VaultUseAttemptEvent],
        at: i64,
    ) -> Result<(), ReadModelError> {
        for event in events {
            let attempt_id = raw_attempt_id(
                &trogon_agent_vault_domain::attempt::event_attempt_id(event)
                    .ok_or(ReadModelError::MissingId)?
                    .value,
            )?;
            self.todo.apply_attempt(event)?;
            let entry = self.attempts.entry(attempt_id.clone()).or_insert_with(|| AttemptEntry {
                vault_id: vault_id.to_owned(),
                agent_id: agent_id.to_owned(),
                view: VaultUseAttemptView::default(),
                started_at: at,
                updated_at: at,
            });
            entry.view.apply(event)?;
            // A claim is bookkeeping for the processors, not a fact about the attempt.
            if matches!(
                event.event,
                Some(VaultUseAttemptEventCase::VaultUseAttemptDispatched(_))
            ) {
                continue;
            }
            entry.updated_at = at;
            let mut record = history_record(at, "attempt", event.event_type());
            record.attempt_id = Some(attempt_id);
            record.agent_id = Some(agent_id.to_owned());
            record.item_id = entry.view.item_id();
            record.use_kind = entry.view.use_kind().map(|kind| kind.as_str().to_owned());
            if matches!(event.event, Some(VaultUseAttemptEventCase::VaultUseAttemptStarted(_))) {
                record.origin = entry.view.origin();
                record.submit = entry.view.submit();
            }
            if record.kind.ends_with("Failed")
                && let Some(AttemptOutcome::Failed(reason)) = entry.view.outcome()
            {
                record.reason = Some(reason.as_str().to_owned());
            }
            self.record(vault_id, record);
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

/// The name of an event as the history shows it: the last segment of its
/// proto type name.
fn history_record<E>(at: i64, stream: &str, event_type: Result<&'static str, E>) -> HistoryRecord {
    let kind = event_type
        .ok()
        .and_then(|name| name.rsplit('.').next())
        .unwrap_or("Unknown")
        .to_owned();
    HistoryRecord {
        at,
        stream: stream.to_owned(),
        kind,
        ..HistoryRecord::default()
    }
}

fn reserved_vault(event: &v1alpha1::VaultItemEvent) -> Result<Option<String>, ReadModelError> {
    let Some(case) = event.event.as_ref() else {
        return Ok(None);
    };
    let vault = match case {
        VaultItemEventCase::LoginReserved(e) => e.vault_id.as_option(),
        VaultItemEventCase::PaymentCardReserved(e) => e.vault_id.as_option(),
        VaultItemEventCase::ContactReserved(e) => e.vault_id.as_option(),
        VaultItemEventCase::EnvironmentSecretReserved(e) => e.vault_id.as_option(),
        _ => None,
    };
    let Some(vault) = vault else {
        return Ok(None);
    };
    raw_vault_id(&vault.value).map(Some)
}
