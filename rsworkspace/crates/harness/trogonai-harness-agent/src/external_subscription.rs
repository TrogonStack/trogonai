//! Host-owned subscriptions retain event identity independently of execution.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use trogonai_harness_host::handoff::HandoffError;
use trogonai_harness_host::journal::{JournalId, JournalSequence, JournalStoreError};
use trogonai_harness_types::UnixMillis;

use crate::external_work::{DeliveryId, ExternalOperationId, ProducerId};
use crate::portable_journal::JournalError;

pub use crate::constants::{
    MAX_SUBSCRIPTION_EVENT_BYTES, MAX_SUBSCRIPTION_EVENTS, MAX_SUBSCRIPTION_REORDER, MAX_SUBSCRIPTION_RETAINED_BYTES,
    MAX_SUBSCRIPTIONS,
};

/// A host-issued subscription identity, never a callback routing authority.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SubscriptionId(JournalId);

impl SubscriptionId {
    /// Validates a bounded opaque identity.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The admitted identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// The nonzero lifecycle generation selected by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SubscriptionGeneration(NonZeroU64);

impl SubscriptionGeneration {
    /// Rejects the uninitialized generation.
    pub fn new(value: u64) -> Result<Self, SubscriptionError> {
        NonZeroU64::new(value).map(Self).ok_or(SubscriptionError::Invalid)
    }

    /// The exact generation retained by a delivery.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// An admitted producer credential generation, without credential material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProducerGeneration(NonZeroU64);

impl ProducerGeneration {
    /// Rejects the uninitialized producer binding.
    pub fn new(value: u64) -> Result<Self, SubscriptionError> {
        NonZeroU64::new(value).map(Self).ok_or(SubscriptionError::Invalid)
    }

    /// The host binding generation.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// A producer's stable position within one subscription generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProducerPosition(NonZeroU64);

impl ProducerPosition {
    /// Positions start at one and cannot wrap.
    pub fn new(value: u64) -> Result<Self, SubscriptionError> {
        NonZeroU64::new(value).map(Self).ok_or(SubscriptionError::Invalid)
    }

    /// The producer's position, distinct from durable arrival sequence.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Host registration tied to an already admitted external operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionRegistration {
    /// Host-selected subscription identity.
    pub id: SubscriptionId,
    /// Exact operation whose initial result establishes the relationship.
    pub operation: ExternalOperationId,
    /// Initial lifecycle generation.
    pub generation: SubscriptionGeneration,
    /// Host-owned expiry, evaluated against admitted host time.
    pub expires_at: UnixMillis,
}

/// Callback classification cannot select execution policy or child authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionEventKind {
    /// Data to observe at a safe provider boundary.
    Trigger,
    /// Display-only data, never a reason to invoke the model.
    Progress,
    /// Terminal producer evidence, ordered with preceding events.
    Final,
}

/// Exact producer data; it is neither user steering nor a tool completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionEvent {
    /// Host registration resolved inside the admitted session scope.
    pub subscription: SubscriptionId,
    /// Lifecycle generation supplied by the controlled producer.
    pub generation: SubscriptionGeneration,
    /// Stable producer ordering position.
    pub position: ProducerPosition,
    /// Stable identity preserved across transport retries.
    pub delivery: DeliveryId,
    /// Data classification under the host's fixed inline policy.
    pub kind: SubscriptionEventKind,
    /// Untrusted observation bytes retained verbatim.
    pub text: String,
}

/// Durable receipt acknowledges input, never effect authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionReceipt {
    /// Producer selected by host configuration.
    pub producer: ProducerId,
    /// Exact admitted event, including its stable identity and bytes.
    pub event: SubscriptionEvent,
    /// Durable arrival position, independent of producer ordering.
    pub arrival: JournalSequence,
}

/// Local lifecycle remains authoritative when remote cleanup is uncertain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionStatus {
    /// Initial operation has not yet settled its result.
    PendingEstablishment,
    /// Events may be admitted under the current generation.
    Active,
    /// A sequenced final event closed local admission.
    Final,
    /// Host cancellation immediately revoked active work.
    LocallyRevoked,
    /// The host-owned expiry closed active work.
    Expired,
}

/// Remote stop evidence cannot restore local admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteCleanup {
    /// No cancellation was requested.
    NotRequested,
    /// Local revocation is durable; remote ownership may remain.
    Requested,
    /// A trusted host transport confirmed remote closure.
    Confirmed,
}

/// Inspectable host-owned lifecycle and remote-orphan accounting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionState {
    /// Original registration, including expiry and generation.
    pub registration: SubscriptionRegistration,
    /// Host-admitted producer.
    pub producer: ProducerId,
    /// Credential binding without any credential value.
    pub producer_generation: ProducerGeneration,
    /// Current local lifecycle.
    pub status: SubscriptionStatus,
    /// Remote cleanup evidence is independent of local revocation.
    pub remote_cleanup: RemoteCleanup,
}

/// Bound on a single claimed application pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionDrainLimit(usize);

impl SubscriptionDrainLimit {
    /// Refuses empty and unbounded drains.
    pub fn new(value: usize) -> Result<Self, SubscriptionError> {
        if (1..=32).contains(&value) {
            Ok(Self(value))
        } else {
            Err(SubscriptionError::Invalid)
        }
    }

    /// Maximum observations a pass may apply.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// A bounded pass retains deferred events and receipts after application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionDrain {
    /// Exactly the receipts applied by this pass.
    pub applied: Vec<SubscriptionReceipt>,
    /// Accepted events still waiting for a safe boundary or producer gap.
    pub deferred: usize,
}

/// Refusal classifications retain uncertainty instead of granting authority.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubscriptionError {
    /// The execution path is not implemented by this build.
    #[error("external subscriptions unsupported")]
    Unsupported,
    /// No registration exists in the host-resolved scope.
    #[error("unknown external subscription")]
    Unknown,
    /// The same identity names different exact data.
    #[error("external subscription identity conflict")]
    Conflict,
    /// Lifecycle ordering or an input value is invalid.
    #[error("invalid external subscription transition")]
    Invalid,
    /// The producer or lifecycle generation no longer owns admission.
    #[error("stale external subscription generation")]
    StaleGeneration,
    /// Local terminal state refuses new active work.
    #[error("external subscription closed")]
    Closed,
    /// Producer position exceeds the bounded reorder window.
    #[error("external subscription reorder bound exceeded")]
    OutOfOrder,
    /// A retained-state or event budget is full; no receipt was evicted.
    #[error("external subscription capacity exhausted")]
    Capacity,
    /// Host authority refused the requested mutation.
    #[error(transparent)]
    Authority(#[from] HandoffError),
    /// Storage did not acknowledge a lifecycle change.
    #[error(transparent)]
    Journal(#[from] JournalError),
}

/// A durable host-authorized lifecycle mutation or producer intake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionChange {
    /// Host-resolved producer.
    pub producer: ProducerId,
    /// Credential binding selected by the host.
    pub binding: ProducerGeneration,
    /// Host time at admission, never callback time.
    pub now: UnixMillis,
    /// Exact requested transition.
    pub action: SubscriptionAction,
}

/// Versioned subscription mutation payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubscriptionAction {
    /// Establishes a host-selected relationship to an existing operation.
    Establish {
        /// Original host-selected relationship.
        registration: SubscriptionRegistration,
    },
    /// Activates the relationship after its initial result was applied.
    Activate {
        /// Host-registered relationship identity.
        subscription: SubscriptionId,
    },
    /// Retains exact producer data without executing it.
    Accept {
        /// Exact producer event and stable identity.
        event: SubscriptionEvent,
    },
    /// Applies a bounded ordered prefix at a safe boundary.
    Apply {
        /// Exact ordered prefix being durably applied.
        receipts: Vec<SubscriptionReceipt>,
    },
    /// Rotates an active generation under current worker authority.
    Renew {
        /// Relationship being renewed.
        subscription: SubscriptionId,
        /// Required current generation.
        previous: SubscriptionGeneration,
        /// Monotonic successor lifecycle generation.
        next: SubscriptionGeneration,
        /// Renewed host-owned expiry.
        expires_at: UnixMillis,
    },
    /// Revokes local work independently of remote stop.
    Cancel {
        /// Host-registered relationship identity.
        subscription: SubscriptionId,
    },
    /// Closes an expired host-owned relationship.
    Expire {
        /// Host-registered relationship identity.
        subscription: SubscriptionId,
    },
    /// Records trusted transport evidence for remote closure.
    RemoteClosed {
        /// Host-registered relationship identity.
        subscription: SubscriptionId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    state: SubscriptionState,
    next_accept: u64,
    next_apply: u64,
    final_position: Option<ProducerPosition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Disposition {
    Pending,
    Applied,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retained {
    receipt: SubscriptionReceipt,
    disposition: Disposition,
}

/// Bounded canonical subscription state retained in the portable journal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionBook {
    records: Vec<Record>,
    events: Vec<Retained>,
}

impl SubscriptionBook {
    /// Whether any durable relationship has been established.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.events.is_empty()
    }

    /// Exact lifecycle, including retained terminal and remote cleanup evidence.
    pub fn inspect(&self, producer: &ProducerId, id: &SubscriptionId) -> Result<&SubscriptionState, SubscriptionError> {
        self.records
            .iter()
            .find(|r| &r.state.producer == producer && &r.state.registration.id == id)
            .map(|r| &r.state)
            .ok_or(SubscriptionError::Unknown)
    }

    /// Pending exact deliveries in durable arrival order.
    pub fn pending(&self, producer: &ProducerId) -> Vec<SubscriptionReceipt> {
        self.events
            .iter()
            .filter(|e| e.disposition == Disposition::Pending && &e.receipt.producer == producer)
            .map(|e| e.receipt.clone())
            .collect()
    }

    /// Exact receipt survives application, withdrawal and terminal lifecycle.
    pub fn receipt(
        &self,
        producer: &ProducerId,
        event: &SubscriptionEvent,
    ) -> Result<Option<&SubscriptionReceipt>, SubscriptionError> {
        if let Some(retained) = self.events.iter().find(|e| {
            &e.receipt.producer == producer
                && e.receipt.event.subscription == event.subscription
                && e.receipt.event.generation == event.generation
                && (e.receipt.event.delivery == event.delivery || e.receipt.event.position == event.position)
        }) {
            return if retained.receipt.event == *event {
                Ok(Some(&retained.receipt))
            } else {
                Err(SubscriptionError::Conflict)
            };
        }
        Ok(None)
    }

    fn record(&self, producer: &ProducerId, id: &SubscriptionId) -> Result<usize, SubscriptionError> {
        self.records
            .iter()
            .position(|r| &r.state.producer == producer && &r.state.registration.id == id)
            .ok_or(SubscriptionError::Unknown)
    }

    /// Selects a bounded ordered prefix without changing retained state.
    pub fn ready(
        &self,
        producer: &ProducerId,
        limit: SubscriptionDrainLimit,
        safe: bool,
        now: UnixMillis,
    ) -> Vec<SubscriptionReceipt> {
        self.select_ready(producer, None, limit, safe, now)
    }

    /// Selects ordered data belonging to one configured credential generation.
    pub fn ready_for_binding(
        &self,
        producer: &ProducerId,
        binding: ProducerGeneration,
        limit: SubscriptionDrainLimit,
        safe: bool,
        now: UnixMillis,
    ) -> Vec<SubscriptionReceipt> {
        self.select_ready(producer, Some(binding), limit, safe, now)
    }

    fn select_ready(
        &self,
        producer: &ProducerId,
        binding: Option<ProducerGeneration>,
        limit: SubscriptionDrainLimit,
        safe: bool,
        now: UnixMillis,
    ) -> Vec<SubscriptionReceipt> {
        if !safe {
            return Vec::new();
        }
        let mut next: Vec<_> = self.records.iter().map(|r| r.next_apply).collect();
        let mut selected = Vec::new();
        loop {
            let before = selected.len();
            for (index, record) in self.records.iter().enumerate() {
                if selected.len() == limit.get() {
                    return selected;
                }
                if &record.state.producer != producer
                    || binding.is_some_and(|binding| record.state.producer_generation != binding)
                    || record.state.status != SubscriptionStatus::Active
                    || now >= record.state.registration.expires_at
                {
                    continue;
                }
                if let Some(event) = self.events.iter().find(|e| {
                    e.disposition == Disposition::Pending
                        && e.receipt.event.subscription == record.state.registration.id
                        && e.receipt.event.generation == record.state.registration.generation
                        && e.receipt.event.position.get() == next[index]
                }) {
                    selected.push(event.receipt.clone());
                    next[index] = next[index].saturating_add(1);
                }
            }
            if selected.len() == before {
                return selected;
            }
        }
    }

    /// Detects ordered observation data for the bound live producer generation.
    ///
    /// Progress-only prefixes do not request model work. The entire retained
    /// prefix is inspected without cloning deliveries, even across drain pages.
    #[must_use]
    pub fn has_ready_observation(&self, producer: &ProducerId, binding: ProducerGeneration, now: UnixMillis) -> bool {
        self.ready_observation(producer, binding, now).is_some()
    }

    /// The first ordered observation that can request this bound continuation.
    pub fn ready_observation(
        &self,
        producer: &ProducerId,
        binding: ProducerGeneration,
        now: UnixMillis,
    ) -> Option<&SubscriptionReceipt> {
        self.records
            .iter()
            .find_map(|record| self.record_observation(record, producer, binding, now))
    }

    /// Captures the first eligible observation per relationship, within retained bounds.
    #[must_use]
    pub fn ready_observations(
        &self,
        producer: &ProducerId,
        binding: ProducerGeneration,
        now: UnixMillis,
    ) -> Vec<SubscriptionReceipt> {
        self.records
            .iter()
            .filter_map(|record| self.record_observation(record, producer, binding, now))
            .cloned()
            .collect()
    }

    fn record_observation<'a>(
        &'a self,
        record: &Record,
        producer: &ProducerId,
        binding: ProducerGeneration,
        now: UnixMillis,
    ) -> Option<&'a SubscriptionReceipt> {
        if &record.state.producer != producer
            || record.state.producer_generation != binding
            || record.state.status != SubscriptionStatus::Active
            || now >= record.state.registration.expires_at
        {
            return None;
        }
        let mut position = record.next_apply;
        for _ in 0..self.events.len() {
            let retained = self.events.iter().find(|retained| {
                retained.disposition == Disposition::Pending
                    && &retained.receipt.producer == producer
                    && retained.receipt.event.subscription == record.state.registration.id
                    && retained.receipt.event.generation == record.state.registration.generation
                    && retained.receipt.event.position.get() == position
            })?;
            if retained.receipt.event.kind != SubscriptionEventKind::Progress {
                return Some(&retained.receipt);
            }
            position = position.checked_add(1)?;
        }
        None
    }

    /// Whether this exact observation was applied rather than withdrawn.
    #[must_use]
    pub fn observation_applied(&self, receipt: &SubscriptionReceipt) -> bool {
        receipt.event.kind != SubscriptionEventKind::Progress
            && self
                .events
                .iter()
                .any(|retained| retained.disposition == Disposition::Applied && retained.receipt == *receipt)
    }

    fn withdraw(&mut self, id: &SubscriptionId) {
        for retained in &mut self.events {
            if &retained.receipt.event.subscription == id && retained.disposition == Disposition::Pending {
                retained.disposition = Disposition::Withdrawn;
            }
        }
    }

    /// Validates a mutation against canonical execution and returns its successor.
    pub fn transition(
        &self,
        change: &SubscriptionChange,
        operations: &[crate::external_work::ExternalOperation],
        arrival: JournalSequence,
        safe: bool,
    ) -> Result<Self, SubscriptionError> {
        let mut next = self.clone();
        let producer = &change.producer;
        match &change.action {
            SubscriptionAction::Establish { registration } => {
                let operation = operations
                    .iter()
                    .find(|o| o.producer() == producer && o.registration().id == registration.operation)
                    .ok_or(SubscriptionError::Unknown)?;
                if operation.is_closed() || registration.expires_at <= change.now || registration.generation.get() != 1
                {
                    return Err(SubscriptionError::Invalid);
                }
                if let Some(record) = self.records.iter().find(|r| r.state.registration.id == registration.id) {
                    return if record.state.producer == *producer
                        && record.state.registration == *registration
                        && record.state.producer_generation == change.binding
                    {
                        Ok(next)
                    } else {
                        Err(SubscriptionError::Conflict)
                    };
                }
                if self.records.len() >= MAX_SUBSCRIPTIONS {
                    return Err(SubscriptionError::Capacity);
                }
                next.records.push(Record {
                    state: SubscriptionState {
                        registration: registration.clone(),
                        producer: producer.clone(),
                        producer_generation: change.binding,
                        status: SubscriptionStatus::PendingEstablishment,
                        remote_cleanup: RemoteCleanup::NotRequested,
                    },
                    next_accept: 1,
                    next_apply: 1,
                    final_position: None,
                });
            }
            SubscriptionAction::Accept { event } => {
                let index = self.record(producer, &event.subscription)?;
                let record = &self.records[index];
                if change.binding != record.state.producer_generation
                    || event.generation != record.state.registration.generation
                {
                    return Err(SubscriptionError::StaleGeneration);
                }
                if self.receipt(producer, event)?.is_some() {
                    return Ok(next);
                }
                if record.state.status == SubscriptionStatus::PendingEstablishment {
                    return Err(SubscriptionError::Invalid);
                }
                if record.state.status != SubscriptionStatus::Active
                    || change.now >= record.state.registration.expires_at
                {
                    return Err(SubscriptionError::Closed);
                }
                if event.position.get() < record.next_accept {
                    return Err(SubscriptionError::Conflict);
                }
                if event.position.get().saturating_sub(record.next_accept) > MAX_SUBSCRIPTION_REORDER {
                    return Err(SubscriptionError::OutOfOrder);
                }
                if record.final_position.is_some_and(|last| event.position > last) {
                    return Err(SubscriptionError::Closed);
                }
                if event.kind == SubscriptionEventKind::Final
                    && (record.final_position.is_some()
                        || self.events.iter().any(|e| {
                            e.receipt.event.subscription == event.subscription
                                && e.receipt.event.generation == event.generation
                                && e.receipt.event.position > event.position
                        }))
                {
                    return Err(SubscriptionError::Conflict);
                }
                if event.text.len() > MAX_SUBSCRIPTION_EVENT_BYTES || self.events.len() >= MAX_SUBSCRIPTION_EVENTS {
                    return Err(SubscriptionError::Capacity);
                }
                next.events.push(Retained {
                    receipt: SubscriptionReceipt {
                        producer: producer.clone(),
                        event: event.clone(),
                        arrival,
                    },
                    disposition: Disposition::Pending,
                });
                if event.kind == SubscriptionEventKind::Final {
                    next.records[index].final_position = Some(event.position);
                }
                while next.events.iter().any(|e| {
                    e.receipt.event.subscription == event.subscription
                        && e.receipt.event.generation == event.generation
                        && e.receipt.event.position.get() == next.records[index].next_accept
                }) {
                    next.records[index].next_accept = next.records[index]
                        .next_accept
                        .checked_add(1)
                        .ok_or(SubscriptionError::Invalid)?;
                }
            }
            SubscriptionAction::Apply { receipts } => {
                let limit = SubscriptionDrainLimit::new(receipts.len())?;
                if self.ready_for_binding(producer, change.binding, limit, safe, change.now) != *receipts {
                    return Err(SubscriptionError::Invalid);
                }
                for receipt in receipts {
                    let index = self.record(producer, &receipt.event.subscription)?;
                    if self.records[index].state.producer_generation != change.binding {
                        return Err(SubscriptionError::StaleGeneration);
                    }
                    let retained = next
                        .events
                        .iter_mut()
                        .find(|e| e.receipt == *receipt)
                        .ok_or(SubscriptionError::Invalid)?;
                    retained.disposition = Disposition::Applied;
                    next.records[index].next_apply = next.records[index]
                        .next_apply
                        .checked_add(1)
                        .ok_or(SubscriptionError::Invalid)?;
                    if receipt.event.kind == SubscriptionEventKind::Final {
                        next.records[index].state.status = SubscriptionStatus::Final;
                    }
                }
            }
            action => {
                let id = match action {
                    SubscriptionAction::Activate { subscription }
                    | SubscriptionAction::Renew { subscription, .. }
                    | SubscriptionAction::Cancel { subscription }
                    | SubscriptionAction::Expire { subscription }
                    | SubscriptionAction::RemoteClosed { subscription } => subscription,
                    _ => return Err(SubscriptionError::Invalid),
                };
                let index = self.record(producer, id)?;
                let state = &self.records[index].state;
                if !matches!(action, SubscriptionAction::Renew { .. }) && state.producer_generation != change.binding {
                    return Err(SubscriptionError::StaleGeneration);
                }
                match action {
                    SubscriptionAction::Activate { .. } => {
                        if state.status == SubscriptionStatus::Active {
                            return Ok(next);
                        }
                        if state.status != SubscriptionStatus::PendingEstablishment
                            || change.now >= state.registration.expires_at
                        {
                            return Err(SubscriptionError::Closed);
                        }
                        if !operations.iter().any(|o| {
                            o.producer() == producer
                                && o.registration().id == state.registration.operation
                                && o.is_applied()
                        }) {
                            return Err(SubscriptionError::Invalid);
                        }
                        next.records[index].state.status = SubscriptionStatus::Active;
                    }
                    SubscriptionAction::Renew {
                        previous,
                        next: generation,
                        expires_at,
                        ..
                    } => {
                        if state.status != SubscriptionStatus::Active || change.now >= state.registration.expires_at {
                            return Err(SubscriptionError::Closed);
                        }
                        if *previous != state.registration.generation
                            || previous.get().checked_add(1) != Some(generation.get())
                            || change.binding.get() <= state.producer_generation.get()
                            || *expires_at <= change.now
                        {
                            return Err(SubscriptionError::StaleGeneration);
                        }
                        next.withdraw(id);
                        let record = &mut next.records[index];
                        record.state.registration.generation = *generation;
                        record.state.registration.expires_at = *expires_at;
                        record.state.producer_generation = change.binding;
                        record.next_accept = 1;
                        record.next_apply = 1;
                        record.final_position = None;
                    }
                    SubscriptionAction::Cancel { .. } => {
                        if matches!(
                            state.status,
                            SubscriptionStatus::PendingEstablishment | SubscriptionStatus::Active
                        ) {
                            next.withdraw(id);
                            next.records[index].state.status = SubscriptionStatus::LocallyRevoked;
                            next.records[index].state.remote_cleanup = RemoteCleanup::Requested;
                        }
                    }
                    SubscriptionAction::Expire { .. } => {
                        if change.now < state.registration.expires_at {
                            return Err(SubscriptionError::Invalid);
                        }
                        if matches!(
                            state.status,
                            SubscriptionStatus::PendingEstablishment | SubscriptionStatus::Active
                        ) {
                            next.withdraw(id);
                            next.records[index].state.status = SubscriptionStatus::Expired;
                            next.records[index].state.remote_cleanup = RemoteCleanup::Requested;
                        }
                    }
                    SubscriptionAction::RemoteClosed { .. } => {
                        if state.remote_cleanup == RemoteCleanup::NotRequested {
                            return Err(SubscriptionError::Invalid);
                        }
                        next.records[index].state.remote_cleanup = RemoteCleanup::Confirmed;
                    }
                    _ => return Err(SubscriptionError::Invalid),
                }
            }
        }
        next.validate(arrival)?;
        Ok(next)
    }

    pub(crate) fn validate(&self, sequence: JournalSequence) -> Result<(), SubscriptionError> {
        if self.records.len() > MAX_SUBSCRIPTIONS
            || self.events.len() > MAX_SUBSCRIPTION_EVENTS
            || serde_json::to_vec(self).map_err(|_| SubscriptionError::Invalid)?.len() > MAX_SUBSCRIPTION_RETAINED_BYTES
        {
            return Err(SubscriptionError::Capacity);
        }
        let mut ids = std::collections::HashSet::new();
        for record in &self.records {
            if !ids.insert(&record.state.registration.id)
                || record.next_accept > MAX_SUBSCRIPTION_EVENTS as u64 + 1
                || record.next_accept == 0
                || record.next_apply == 0
                || record.next_apply > record.next_accept
            {
                return Err(SubscriptionError::Invalid);
            }
        }
        let mut previous = None;
        let mut deliveries = std::collections::HashSet::new();
        let mut positions = std::collections::HashSet::new();
        for event in &self.events {
            let receipt = &event.receipt;
            let e = &receipt.event;
            let state = self.inspect(&receipt.producer, &e.subscription)?;
            if receipt.arrival.get() == 0
                || receipt.arrival > sequence
                || previous.is_some_and(|p| receipt.arrival <= p)
                || e.text.len() > MAX_SUBSCRIPTION_EVENT_BYTES
                || e.generation > state.registration.generation
                || !deliveries.insert((&e.subscription, e.generation, &e.delivery))
                || !positions.insert((&e.subscription, e.generation, e.position))
            {
                return Err(SubscriptionError::Invalid);
            }
            if event.disposition == Disposition::Pending
                && (state.status != SubscriptionStatus::Active || e.generation != state.registration.generation)
            {
                return Err(SubscriptionError::Invalid);
            }
            previous = Some(receipt.arrival);
        }
        Ok(())
    }

    pub(crate) fn intake_extension_events(&self, next: &Self) -> Option<u64> {
        if self.records.len() != next.records.len() || !next.events.starts_with(&self.events) {
            return None;
        }
        let mut expected = self.clone();
        for added in &next.events[self.events.len()..] {
            if added.disposition != Disposition::Pending {
                return None;
            }
            let event = &added.receipt.event;
            let index = expected.record(&added.receipt.producer, &event.subscription).ok()?;
            if expected.records[index].state.registration.generation != event.generation {
                return None;
            }
            if event.kind == SubscriptionEventKind::Final {
                expected.records[index].final_position = Some(event.position);
            }
            expected.events.push(added.clone());
            while expected.events.iter().any(|e| {
                e.receipt.event.subscription == event.subscription
                    && e.receipt.event.generation == event.generation
                    && e.receipt.event.position.get() == expected.records[index].next_accept
            }) {
                expected.records[index].next_accept = expected.records[index].next_accept.checked_add(1)?;
            }
        }
        (expected == *next).then_some((next.events.len() - self.events.len()) as u64)
    }
}
