use crate::{
    board::{ChannelPath, valid_board_id, valid_issue_id},
    issue::{Issue, IssueError},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TransferId(String);

impl TransferId {
    pub fn parse(value: impl Into<String>) -> Result<Self, TransferSagaError> {
        let value = value.into();
        if value.len() != 64
            || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
            || value != value.to_ascii_lowercase()
        {
            return Err(TransferSagaError::Invalid("transfer id"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TransferId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLocation {
    pub board: String,
    pub id: String,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub transfer_id: TransferId,
    pub source: IssueLocation,
    pub destination: IssueLocation,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferIdentity {
    pub source: IssueLocation,
    pub destination_board: String,
    pub actor: String,
    pub key: String,
    pub expected: Option<u64>,
}

impl TransferIdentity {
    pub fn new(
        source: IssueLocation,
        destination_board: impl Into<String>,
        actor: impl Into<String>,
        key: impl Into<String>,
        expected: Option<u64>,
    ) -> Result<Self, TransferSagaError> {
        let identity = Self {
            source,
            destination_board: destination_board.into(),
            actor: actor.into(),
            key: key.into(),
            expected,
        };
        identity.validate()?;
        Ok(identity)
    }

    pub fn validate(&self) -> Result<(), TransferSagaError> {
        if !valid_board_id(&self.source.board)
            || !valid_issue_id(&self.source.id)
            || self.source.number == 0
            || !valid_board_id(&self.destination_board)
            || self.destination_board == self.source.board
            || self.actor.trim().is_empty()
            || self.key.trim().is_empty()
            || self.key.len() > 512
        {
            return Err(TransferSagaError::Invalid("transfer identity"));
        }
        Ok(())
    }

    pub fn id(&self) -> TransferId {
        TransferId(trogonai_board_issues_proto::transfer_identity_digest(
            &self.source.board,
            &self.source.id,
            self.source.number,
            &self.destination_board,
            &self.actor,
            &self.key,
            self.expected,
        ))
    }

    pub fn request_key(&self) -> TransferRequestKey {
        TransferRequestKey {
            actor: self.actor.clone(),
            key: self.key.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TransferRequestKey {
    pub actor: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferLock {
    pub id: TransferId,
    pub identity: TransferIdentity,
    pub issue: Issue,
    pub home: String,
    pub home_number: u64,
    pub deadline_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_step_id: Option<String>,
}

fn validate_destination_step(step: Option<&str>) -> Result<(), TransferSagaError> {
    if step.is_some_and(|id| crate::workflow_step::WorkflowStepId::parse(id).is_err()) {
        return Err(TransferSagaError::Invalid("transfer destination step"));
    }
    Ok(())
}

impl TransferLock {
    pub fn new(
        identity: TransferIdentity,
        issue: Issue,
        home: impl Into<String>,
        home_number: u64,
        deadline_ms: u64,
    ) -> Result<Self, TransferSagaError> {
        let lock = Self {
            id: identity.id(),
            identity,
            issue,
            home: home.into(),
            home_number,
            deadline_ms,
            destination_step_id: None,
        };
        lock.validate()?;
        Ok(lock)
    }

    pub fn with_destination_step(mut self, destination_step_id: Option<String>) -> Result<Self, TransferSagaError> {
        self.destination_step_id = destination_step_id;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), TransferSagaError> {
        self.identity.validate()?;
        if self.id != self.identity.id()
            || self.issue.id != self.identity.source.id
            || self.issue.number != self.identity.source.number
            || !valid_board_id(&self.home)
            || self.home_number == 0
            || self.deadline_ms == 0
        {
            return Err(TransferSagaError::Invalid("transfer lock"));
        }
        validate_destination_step(self.destination_step_id.as_deref())?;
        if self
            .identity
            .expected
            .is_some_and(|expected| expected != self.issue.revision)
        {
            return Err(TransferSagaError::Invalid("transfer lock revision"));
        }
        Ok(())
    }

    pub fn is_live_at(&self, now_ms: u64) -> bool {
        now_ms < self.deadline_ms
    }

    pub fn is_abandoned_at(&self, now_ms: u64) -> bool {
        !self.is_live_at(now_ms)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transfer {
    pub receipt: TransferReceipt,
    pub home: String,
    pub home_number: u64,
    pub channel: ChannelPath,
    pub actor: String,
    pub key: String,
    pub expected: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_step_id: Option<String>,
}

impl Transfer {
    pub fn from_lock(lock: &TransferLock, receipt: TransferReceipt) -> Result<Self, TransferSagaError> {
        let transfer = Self {
            receipt,
            home: lock.home.clone(),
            home_number: lock.home_number,
            channel: lock.issue.data.channel.clone(),
            actor: lock.identity.actor.clone(),
            key: lock.identity.key.clone(),
            expected: lock.identity.expected,
            destination_step_id: lock.destination_step_id.clone(),
        };
        transfer.validate()?;
        if transfer.receipt.transfer_id != lock.id
            || transfer.receipt.source != lock.identity.source
            || transfer.receipt.destination.board != lock.identity.destination_board
        {
            return Err(TransferSagaError::IdentityConflict);
        }
        Ok(transfer)
    }

    pub fn identity(&self) -> TransferIdentity {
        TransferIdentity {
            source: self.receipt.source.clone(),
            destination_board: self.receipt.destination.board.clone(),
            actor: self.actor.clone(),
            key: self.key.clone(),
            expected: self.expected,
        }
    }

    pub fn id(&self) -> TransferId {
        self.identity().id()
    }

    pub fn validate(&self) -> Result<(), TransferSagaError> {
        let identity = self.identity();
        identity.validate()?;
        if self.receipt.transfer_id != identity.id()
            || self.receipt.source.id != self.receipt.destination.id
            || self.receipt.destination.number == 0
            || self.receipt.revision == 0
            || !valid_board_id(&self.home)
            || self.home_number == 0
        {
            return Err(TransferSagaError::Invalid("transfer"));
        }
        validate_destination_step(self.destination_step_id.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferArrival {
    pub transfer: Transfer,
    pub issue: Box<Issue>,
}

impl TransferArrival {
    pub fn new(transfer: Transfer, issue: Issue) -> Result<Self, TransferSagaError> {
        let arrival = Self {
            transfer,
            issue: Box::new(issue),
        };
        arrival.validate()?;
        Ok(arrival)
    }

    pub fn id(&self) -> TransferId {
        self.transfer.id()
    }

    pub fn validate(&self) -> Result<(), TransferSagaError> {
        self.transfer.validate()?;
        if self.issue.id != self.transfer.receipt.destination.id
            || self.issue.number != self.transfer.receipt.destination.number
            || self.issue.revision != self.transfer.receipt.revision
            || self.issue.data.channel != self.transfer.channel
        {
            return Err(TransferSagaError::Invalid("transfer arrival"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferDeadlineEvidence {
    pub deadline_ms: u64,
    pub observed_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRejection {
    pub id: TransferId,
    pub identity: TransferIdentity,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_evidence: Option<TransferDeadlineEvidence>,
}

impl TransferRejection {
    pub fn new(identity: TransferIdentity, reason: impl Into<String>) -> Result<Self, TransferSagaError> {
        let rejection = Self {
            id: identity.id(),
            identity,
            reason: reason.into(),
            deadline_evidence: None,
        };
        rejection.validate()?;
        Ok(rejection)
    }

    pub fn abandoned(
        identity: TransferIdentity,
        deadline_ms: u64,
        observed_at_ms: u64,
    ) -> Result<Self, TransferSagaError> {
        let mut rejection = Self::new(identity, "abandoned")?;
        rejection.deadline_evidence = Some(TransferDeadlineEvidence {
            deadline_ms,
            observed_at_ms,
        });
        rejection.validate()?;
        Ok(rejection)
    }

    pub fn validate(&self) -> Result<(), TransferSagaError> {
        self.identity.validate()?;
        if self.deadline_evidence.as_ref().is_some_and(|evidence| {
            self.reason != "abandoned" || evidence.deadline_ms == 0 || evidence.observed_at_ms < evidence.deadline_ms
        }) {
            return Err(TransferSagaError::Invalid("transfer deadline evidence"));
        }
        if self.id != self.identity.id() || self.reason.trim().is_empty() || self.reason.len() > 1024 {
            return Err(TransferSagaError::Invalid("transfer rejection"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TransferDecision {
    Accepted(TransferArrival),
    Rejected(TransferRejection),
}

impl TransferDecision {
    pub fn id(&self) -> TransferId {
        match self {
            Self::Accepted(arrival) => arrival.id(),
            Self::Rejected(rejection) => rejection.id.clone(),
        }
    }

    pub fn request_key(&self) -> TransferRequestKey {
        match self {
            Self::Accepted(arrival) => arrival.transfer.identity().request_key(),
            Self::Rejected(rejection) => rejection.identity.request_key(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TransferCompletion {
    Departed(Transfer),
    Unlocked(TransferRejection),
}

impl TransferCompletion {
    pub fn id(&self) -> TransferId {
        match self {
            Self::Departed(transfer) => transfer.id(),
            Self::Unlocked(rejection) => rejection.id.clone(),
        }
    }

    pub fn request_key(&self) -> TransferRequestKey {
        match self {
            Self::Departed(transfer) => transfer.identity().request_key(),
            Self::Unlocked(rejection) => rejection.identity.request_key(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::large_enum_variant,
    reason = "the lock carries the complete issue needed for durable retries"
)]
pub enum TransferRetry {
    Pending(TransferLock),
    Accepted(Transfer),
    Rejected(TransferRejection),
    Departed(Transfer),
    Unlocked(TransferRejection),
}

impl TransferRetry {
    pub fn id(&self) -> &TransferId {
        match self {
            Self::Pending(lock) => &lock.id,
            Self::Accepted(transfer) | Self::Departed(transfer) => &transfer.receipt.transfer_id,
            Self::Rejected(rejection) | Self::Unlocked(rejection) => &rejection.id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferLockStatus {
    Missing,
    Live,
    Abandoned,
    Settled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::large_enum_variant,
    reason = "the lock carries the complete issue needed for durable retries"
)]
pub enum TransferSagaEvent {
    Locked(TransferLock),
    Arrived(TransferArrival),
    Rejected(TransferRejection),
    Departed(Transfer),
    Unlocked(TransferRejection),
}

impl TransferSagaEvent {
    pub fn id(&self) -> TransferId {
        match self {
            Self::Locked(lock) => lock.id.clone(),
            Self::Arrived(arrival) => arrival.id(),
            Self::Rejected(rejection) | Self::Unlocked(rejection) => rejection.id.clone(),
            Self::Departed(transfer) => transfer.id(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::large_enum_variant,
    reason = "the lock carries the complete issue needed for durable retries"
)]
pub enum TransferCommand {
    Lock(TransferLock),
    Arrive {
        source_lock: Box<TransferLock>,
        arrival: TransferArrival,
    },
    Reject(TransferRejection),
    RejectKeyConflict(TransferRejection),
    Depart(Transfer),
    Unlock(TransferRejection),
}

impl TransferCommand {
    fn event(&self) -> Result<TransferSagaEvent, TransferSagaError> {
        Ok(match self {
            Self::Lock(lock) => {
                lock.validate()?;
                TransferSagaEvent::Locked(lock.clone())
            }
            Self::Arrive { source_lock, arrival } => {
                source_lock.validate()?;
                arrival.validate()?;
                if Transfer::from_lock(source_lock, arrival.transfer.receipt.clone())? != arrival.transfer {
                    return Err(TransferSagaError::IdentityConflict);
                }
                TransferSagaEvent::Arrived(arrival.clone())
            }
            Self::Reject(rejection) => {
                rejection.validate()?;
                TransferSagaEvent::Rejected(rejection.clone())
            }
            Self::RejectKeyConflict(rejection) => {
                rejection.validate()?;
                TransferSagaEvent::Rejected(rejection.clone())
            }
            Self::Depart(transfer) => {
                transfer.validate()?;
                TransferSagaEvent::Departed(transfer.clone())
            }
            Self::Unlock(rejection) => {
                rejection.validate()?;
                TransferSagaEvent::Unlocked(rejection.clone())
            }
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TransferSaga {
    locks: BTreeMap<TransferId, TransferLock>,
    locked_issues: BTreeMap<String, TransferId>,
    requests: BTreeMap<TransferRequestKey, TransferId>,
    decisions: BTreeMap<TransferId, TransferDecision>,
    completions: BTreeMap<TransferId, TransferCompletion>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TransferSagaParts {
    pub locks: Vec<TransferLock>,
    pub decisions: Vec<(TransferId, TransferDecision)>,
    pub completions: Vec<(TransferId, TransferCompletion)>,
    pub requests: Vec<(TransferRequestKey, TransferId)>,
}

impl TransferSaga {
    pub fn decide(&self, command: TransferCommand) -> Result<Option<TransferSagaEvent>, TransferSagaError> {
        let event = command.event()?;
        let mut next = self.clone();
        let changed = match &command {
            TransferCommand::Reject(rejection) => {
                let key = rejection.identity.request_key();
                if self
                    .requests
                    .get(&key)
                    .is_some_and(|existing| existing != &rejection.id)
                {
                    return Err(TransferSagaError::KeyConflict);
                }
                next.apply(&event)?
            }
            TransferCommand::RejectKeyConflict(rejection) => next.apply_key_conflict_rejection(rejection)?,
            _ => next.apply(&event)?,
        };
        Ok(changed.then_some(event))
    }

    pub fn apply(&mut self, event: &TransferSagaEvent) -> Result<bool, TransferSagaError> {
        match event {
            TransferSagaEvent::Locked(lock) => self.apply_lock(lock),
            TransferSagaEvent::Arrived(arrival) => self.apply_arrival(arrival),
            TransferSagaEvent::Rejected(rejection) => self.apply_rejection(rejection),
            TransferSagaEvent::Departed(transfer) => self.apply_departed(transfer),
            TransferSagaEvent::Unlocked(rejection) => self.apply_unlock(rejection),
        }
    }

    fn apply_lock(&mut self, lock: &TransferLock) -> Result<bool, TransferSagaError> {
        lock.validate()?;
        if let Some(existing) = self.locks.get(&lock.id) {
            return if existing == lock {
                Ok(false)
            } else {
                Err(TransferSagaError::IdentityConflict)
            };
        }
        if self.completions.contains_key(&lock.id) {
            return Ok(false);
        }
        if let Some(existing) = self.requests.get(&lock.identity.request_key()) {
            return if existing == &lock.id {
                Ok(false)
            } else {
                Err(TransferSagaError::KeyConflict)
            };
        }
        if let Some(existing) = self.locked_issues.get(&lock.issue.id) {
            return Err(TransferSagaError::IssueLocked {
                transfer_id: existing.to_string(),
            });
        }
        self.requests.insert(lock.identity.request_key(), lock.id.clone());
        self.locked_issues.insert(lock.issue.id.clone(), lock.id.clone());
        self.locks.insert(lock.id.clone(), lock.clone());
        Ok(true)
    }

    fn apply_arrival(&mut self, arrival: &TransferArrival) -> Result<bool, TransferSagaError> {
        arrival.validate()?;
        let id = arrival.id();
        if let Some(existing) = self.decisions.get(&id) {
            return if existing == &TransferDecision::Accepted(arrival.clone()) {
                Ok(false)
            } else {
                Err(TransferSagaError::DecisionConflict)
            };
        }
        if let Some(existing) = self.completions.get(&id) {
            return match existing {
                TransferCompletion::Departed(transfer) if transfer == &arrival.transfer => Ok(false),
                _ => Err(TransferSagaError::Stale),
            };
        }
        if let Some(existing) = self.requests.get(&arrival.transfer.identity().request_key())
            && existing != &id
        {
            return Err(TransferSagaError::KeyConflict);
        }
        if let Some(existing) = self.locked_issues.get(&arrival.issue.id) {
            return Err(TransferSagaError::IssueLocked {
                transfer_id: existing.to_string(),
            });
        }
        self.requests
            .insert(arrival.transfer.identity().request_key(), id.clone());
        self.decisions.insert(id, TransferDecision::Accepted(arrival.clone()));
        Ok(true)
    }

    fn apply_rejection(&mut self, rejection: &TransferRejection) -> Result<bool, TransferSagaError> {
        rejection.validate()?;
        if let Some(existing) = self.decisions.get(&rejection.id) {
            return if existing == &TransferDecision::Rejected(rejection.clone()) {
                Ok(false)
            } else {
                Err(TransferSagaError::DecisionConflict)
            };
        }
        if let Some(existing) = self.completions.get(&rejection.id) {
            return match existing {
                TransferCompletion::Unlocked(existing) if existing == rejection => Ok(false),
                _ => Err(TransferSagaError::Stale),
            };
        }
        let key = rejection.identity.request_key();
        if let Some(existing) = self.requests.get(&key) {
            if existing == &rejection.id {
                self.requests.insert(key, rejection.id.clone());
            }
        } else {
            self.requests.insert(key, rejection.id.clone());
        }
        self.decisions
            .insert(rejection.id.clone(), TransferDecision::Rejected(rejection.clone()));
        Ok(true)
    }

    fn apply_key_conflict_rejection(&mut self, rejection: &TransferRejection) -> Result<bool, TransferSagaError> {
        let key = rejection.identity.request_key();
        if self.requests.get(&key).is_none_or(|existing| existing == &rejection.id) {
            return Err(TransferSagaError::KeyConflict);
        }
        self.apply_rejection(rejection)
    }

    fn apply_departed(&mut self, transfer: &Transfer) -> Result<bool, TransferSagaError> {
        transfer.validate()?;
        let id = transfer.id();
        if let Some(existing) = self.completions.get(&id) {
            return match existing {
                TransferCompletion::Departed(existing) if existing == transfer => Ok(false),
                _ => Err(TransferSagaError::Stale),
            };
        }
        let lock = self.locks.get(&id).cloned().ok_or(TransferSagaError::MissingLock)?;
        if lock.identity != transfer.identity()
            || lock.issue.data.channel != transfer.channel
            || lock.home != transfer.home
            || lock.home_number != transfer.home_number
        {
            return Err(TransferSagaError::IdentityConflict);
        }
        self.locks.remove(&id);
        self.locked_issues.remove(&lock.issue.id);
        self.completions
            .insert(id, TransferCompletion::Departed(transfer.clone()));
        Ok(true)
    }

    fn apply_unlock(&mut self, rejection: &TransferRejection) -> Result<bool, TransferSagaError> {
        rejection.validate()?;
        if let Some(existing) = self.completions.get(&rejection.id) {
            return match existing {
                TransferCompletion::Unlocked(existing) if existing == rejection => Ok(false),
                _ => Err(TransferSagaError::Stale),
            };
        }
        let lock = self
            .locks
            .get(&rejection.id)
            .cloned()
            .ok_or(TransferSagaError::MissingLock)?;
        if lock.identity != rejection.identity {
            return Err(TransferSagaError::IdentityConflict);
        }
        if self.decisions.get(&rejection.id) != Some(&TransferDecision::Rejected(rejection.clone())) {
            return Err(TransferSagaError::RejectionNotDurable);
        }
        self.locks.remove(&rejection.id);
        self.locked_issues.remove(&lock.issue.id);
        self.completions
            .insert(rejection.id.clone(), TransferCompletion::Unlocked(rejection.clone()));
        Ok(true)
    }

    pub fn lock(&self, id: &TransferId) -> Option<&TransferLock> {
        self.locks.get(id)
    }

    pub fn decision(&self, id: &TransferId) -> Option<&TransferDecision> {
        self.decisions.get(id)
    }

    pub fn completion(&self, id: &TransferId) -> Option<&TransferCompletion> {
        self.completions.get(id)
    }

    pub fn lock_for_issue(&self, issue_id: &str) -> Option<&TransferLock> {
        self.locked_issues.get(issue_id).and_then(|id| self.locks.get(id))
    }

    pub fn lock_for_number(&self, number: u64) -> Option<&TransferLock> {
        self.locks.values().find(|lock| lock.identity.source.number == number)
    }

    pub fn ensure_unlocked(&self, issue_id: &str) -> Result<(), TransferSagaError> {
        match self.lock_for_issue(issue_id) {
            Some(lock) => Err(TransferSagaError::IssueLocked {
                transfer_id: lock.id.to_string(),
            }),
            None => Ok(()),
        }
    }

    pub fn lock_status(&self, id: &TransferId, now_ms: u64) -> TransferLockStatus {
        if let Some(lock) = self.locks.get(id) {
            if lock.is_live_at(now_ms) {
                TransferLockStatus::Live
            } else {
                TransferLockStatus::Abandoned
            }
        } else if self.completions.contains_key(id) {
            TransferLockStatus::Settled
        } else {
            TransferLockStatus::Missing
        }
    }

    pub fn live_locks(&self, now_ms: u64) -> impl Iterator<Item = &TransferLock> {
        self.locks.values().filter(move |lock| lock.is_live_at(now_ms))
    }

    pub fn abandoned_locks(&self, now_ms: u64) -> impl Iterator<Item = &TransferLock> {
        self.locks.values().filter(move |lock| lock.is_abandoned_at(now_ms))
    }

    pub fn retry(&self, actor: &str, key: &str) -> Option<TransferRetry> {
        let id = self.requests.get(&TransferRequestKey {
            actor: actor.to_owned(),
            key: key.to_owned(),
        })?;
        if let Some(lock) = self.locks.get(id) {
            return Some(TransferRetry::Pending(lock.clone()));
        }
        if let Some(completion) = self.completions.get(id) {
            return Some(match completion {
                TransferCompletion::Departed(transfer) => TransferRetry::Departed(transfer.clone()),
                TransferCompletion::Unlocked(rejection) => TransferRetry::Unlocked(rejection.clone()),
            });
        }
        match self.decisions.get(id)? {
            TransferDecision::Accepted(arrival) => Some(TransferRetry::Accepted(arrival.transfer.clone())),
            TransferDecision::Rejected(rejection) => Some(TransferRetry::Rejected(rejection.clone())),
        }
    }

    pub fn decision_for_key(&self, actor: &str, key: &str) -> Option<&TransferDecision> {
        let id = self.requests.get(&TransferRequestKey {
            actor: actor.to_owned(),
            key: key.to_owned(),
        })?;
        self.decisions.get(id)
    }

    pub fn locks(&self) -> impl Iterator<Item = &TransferLock> {
        self.locks.values()
    }

    pub fn decisions(&self) -> impl Iterator<Item = (&TransferId, &TransferDecision)> {
        self.decisions.iter()
    }

    pub fn completions(&self) -> impl Iterator<Item = (&TransferId, &TransferCompletion)> {
        self.completions.iter()
    }

    pub fn requests(&self) -> impl Iterator<Item = (&TransferRequestKey, &TransferId)> {
        self.requests.iter()
    }

    pub fn to_parts(&self) -> TransferSagaParts {
        TransferSagaParts {
            locks: self.locks.values().cloned().collect(),
            decisions: self
                .decisions
                .iter()
                .map(|(id, decision)| (id.clone(), decision.clone()))
                .collect(),
            completions: self
                .completions
                .iter()
                .map(|(id, completion)| (id.clone(), completion.clone()))
                .collect(),
            requests: self
                .requests
                .iter()
                .map(|(key, id)| (key.clone(), id.clone()))
                .collect(),
        }
    }

    pub fn from_parts(parts: TransferSagaParts) -> Result<Self, TransferSagaError> {
        let mut saga = Self::default();
        for (id, decision) in parts.decisions {
            match &decision {
                TransferDecision::Accepted(arrival) => arrival.validate()?,
                TransferDecision::Rejected(rejection) => rejection.validate()?,
            }
            if id != decision.id() || saga.decisions.insert(id.clone(), decision.clone()).is_some() {
                return Err(TransferSagaError::IdentityConflict);
            }
        }
        for (id, completion) in parts.completions {
            match &completion {
                TransferCompletion::Departed(transfer) => transfer.validate()?,
                TransferCompletion::Unlocked(rejection) => rejection.validate()?,
            }
            if id != completion.id() || saga.completions.insert(id.clone(), completion.clone()).is_some() {
                return Err(TransferSagaError::IdentityConflict);
            }
        }
        for lock in parts.locks {
            lock.validate()?;
            if saga.locks.insert(lock.id.clone(), lock.clone()).is_some()
                || saga
                    .locked_issues
                    .insert(lock.issue.id.clone(), lock.id.clone())
                    .is_some()
                || saga.completions.contains_key(&lock.id)
            {
                return Err(TransferSagaError::IdentityConflict);
            }
        }
        let provided_requests = parts
            .requests
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<BTreeSet<_>>();
        let mut request_owners = BTreeMap::<TransferRequestKey, BTreeSet<TransferId>>::new();
        for lock in saga.locks.values() {
            request_owners
                .entry(lock.identity.request_key())
                .or_default()
                .insert(lock.id.clone());
        }
        for (id, decision) in &saga.decisions {
            request_owners
                .entry(decision.request_key())
                .or_default()
                .insert(id.clone());
        }
        for (id, completion) in &saga.completions {
            request_owners
                .entry(completion.request_key())
                .or_default()
                .insert(id.clone());
        }
        if request_owners
            .iter()
            .any(|(key, ids)| ids.len() > 1 && !provided_requests.contains(key))
        {
            return Err(TransferSagaError::IdentityConflict);
        }
        for (key, id) in parts.requests {
            if saga.request_key(&id).as_ref() != Some(&key)
                || saga.requests.get(&key).is_some_and(|existing| existing != &id)
            {
                return Err(TransferSagaError::IdentityConflict);
            }
            saga.requests.insert(key, id);
        }
        for lock in saga.locks.values() {
            Self::claim_request(&mut saga.requests, lock.identity.request_key(), lock.id.clone(), false)?;
        }
        for completion in saga.completions.values() {
            Self::claim_request(&mut saga.requests, completion.request_key(), completion.id(), false)?;
        }
        let mut rejected = Vec::new();
        for (id, decision) in &saga.decisions {
            match decision {
                TransferDecision::Accepted(_) => {
                    Self::claim_request(&mut saga.requests, decision.request_key(), id.clone(), false)?;
                }
                TransferDecision::Rejected(_) => rejected.push((decision.request_key(), id.clone())),
            }
        }
        for (key, id) in rejected {
            Self::claim_request(&mut saga.requests, key, id, true)?;
        }
        Ok(saga)
    }

    fn request_key(&self, id: &TransferId) -> Option<TransferRequestKey> {
        if let Some(lock) = self.locks.get(id) {
            return Some(lock.identity.request_key());
        }
        if let Some(decision) = self.decisions.get(id) {
            return Some(decision.request_key());
        }
        self.completions.get(id).map(TransferCompletion::request_key)
    }

    fn claim_request(
        requests: &mut BTreeMap<TransferRequestKey, TransferId>,
        key: TransferRequestKey,
        id: TransferId,
        allow_other_owner: bool,
    ) -> Result<(), TransferSagaError> {
        match requests.get(&key) {
            Some(existing) if existing == &id => Ok(()),
            Some(_) if allow_other_owner => Ok(()),
            Some(_) => Err(TransferSagaError::IdentityConflict),
            None => {
                requests.insert(key, id);
                Ok(())
            }
        }
    }
}

impl trogon_decider::Evolve<TransferSagaEvent> for TransferSaga {
    type Error = TransferSagaError;

    fn evolve(mut self, event: &TransferSagaEvent) -> Result<Self, Self::Error> {
        self.apply(event)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum TransferSagaError {
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("issue is locked for transfer {transfer_id}")]
    IssueLocked { transfer_id: String },
    #[error("idempotency key belongs to a different transfer request")]
    KeyConflict,
    #[error("transfer identity does not match its payload")]
    IdentityConflict,
    #[error("transfer identity already has a different decision")]
    DecisionConflict,
    #[error("transfer lock is missing")]
    MissingLock,
    #[error("transfer rejection is not durable")]
    RejectionNotDurable,
    #[error("stale transfer")]
    Stale,
}

impl From<TransferSagaError> for IssueError {
    fn from(value: TransferSagaError) -> Self {
        match value {
            TransferSagaError::IssueLocked { transfer_id } => Self::TransferLocked { transfer_id },
            TransferSagaError::KeyConflict => Self::KeyConflict,
            TransferSagaError::Invalid(field) => Self::Invalid(field),
            _ => Self::Invalid("issue transfer saga"),
        }
    }
}

#[cfg(test)]
mod tests;
