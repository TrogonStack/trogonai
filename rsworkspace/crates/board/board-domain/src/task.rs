use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimTokenHash([u8; 32]);

impl ClaimTokenHash {
    pub fn from_secret(token: &str) -> Self {
        Self(Sha256::digest(token.as_bytes()).into())
    }

    fn matches(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl std::fmt::Debug for ClaimTokenHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaimTokenHash([redacted])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum VercelTaskCommand {
    Claim {
        lease_ms: u64,
        token_hash: ClaimTokenHash,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<u64>,
    },
    Renew {
        epoch: u64,
        token_hash: ClaimTokenHash,
        lease_ms: u64,
    },
    Release {
        epoch: u64,
        token_hash: ClaimTokenHash,
    },
    Complete {
        epoch: u64,
        token_hash: ClaimTokenHash,
        result: Option<String>,
    },
    Fail {
        epoch: u64,
        token_hash: ClaimTokenHash,
        reason: String,
    },
    Reopen,
    Cancel {
        reason: String,
    },
    Block {
        reason: String,
        kind: Option<String>,
        proof: Option<TaskClaimProof>,
    },
    Unblock,
    Assign {
        assignee: Option<String>,
    },
    SetNeeds {
        needs: BTreeSet<String>,
        completed: BTreeSet<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskClaimProof {
    pub epoch: u64,
    pub token_hash: ClaimTokenHash,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VercelTaskStart {
    pub needs: BTreeSet<String>,
    pub completed: BTreeSet<String>,
    pub assignee: Option<String>,
    pub claim: Option<VercelInitialClaim>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VercelInitialClaim {
    pub lease_ms: u64,
    pub token_hash: ClaimTokenHash,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub holder: String,
    pub epoch: u64,
    pub expires_at_ms: u64,
}

impl Lease {
    pub fn held_by(&self, actor: &str, epoch: u64, now_ms: u64) -> bool {
        self.holder == actor && self.epoch == epoch && now_ms < self.expires_at_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskStatus {
    Created,
    Ready,
    Claimed { lease: Lease },
    Blocked { reason: String },
    Completed,
    Failed { reason: String },
    Canceled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Ready => "ready",
            Self::Claimed { .. } => "claimed",
            Self::Blocked { .. } => "blocked",
            Self::Completed => "completed",
            Self::Failed { .. } => "failed",
            Self::Canceled => "canceled",
        }
    }

    fn terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed { .. } | Self::Canceled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_is_workload: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<WorkCompletion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim_token_hash: Option<ClaimTokenHash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    block_kind: Option<String>,
    status: TaskStatus,
    attempts: u64,
    #[serde(default)]
    workload_only: bool,
    assignee: Option<String>,
    needs: BTreeSet<String>,
    completed_needs: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkDisposition {
    ExecutionCompleted,
    ReviewAccepted,
    ReviewClosed,
    Failed,
    Canceled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkCompletion {
    pub actor: String,
    pub workload: bool,
    pub epoch: u64,
    pub disposition: WorkDisposition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum TaskCommand {
    Claim {
        lease_ms: u64,
    },
    Renew {
        epoch: u64,
        lease_ms: u64,
    },
    Release {
        epoch: u64,
    },
    Complete {
        epoch: u64,
    },
    FinishReview {
        epoch: u64,
        accepted: bool,
    },
    Fail {
        epoch: u64,
        reason: String,
    },
    Block {
        epoch: Option<u64>,
        reason: String,
    },
    Unblock,
    Cancel,
    Reopen,
    Assign {
        assignee: Option<String>,
    },
    SetNeeds {
        needs: BTreeSet<String>,
        completed: BTreeSet<String>,
    },
    DependencyChanged {
        dependency: String,
        completed: bool,
    },
    Expire {
        epoch: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TaskEvent {
    Ready,
    Claimed {
        lease: Lease,
    },
    Renewed {
        expires_at_ms: u64,
    },
    Released,
    Completed,
    Failed {
        reason: String,
    },
    Blocked {
        reason: String,
    },
    Unblocked,
    Canceled,
    Reopened,
    Assigned {
        assignee: Option<String>,
    },
    NeedsChanged {
        needs: BTreeSet<String>,
        completed: BTreeSet<String>,
    },
    Expired,
}

impl TaskEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ready => "task.ready",
            Self::Claimed { .. } => "task.claimed",
            Self::Renewed { .. } => "task.renewed",
            Self::Released => "task.released",
            Self::Completed => "task.completed",
            Self::Failed { .. } => "task.failed",
            Self::Blocked { .. } => "task.blocked",
            Self::Unblocked => "task.unblocked",
            Self::Canceled => "task.canceled",
            Self::Reopened => "task.reopened",
            Self::Assigned { .. } => "task.assigned",
            Self::NeedsChanged { .. } => "task.needs_changed",
            Self::Expired => "task.expired",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskError {
    InvalidState,
    StaleLease,
    ClaimHeld,
    ClaimAssigned,
    ClaimWaiting,
    ClaimBlocked,
    ClaimFinished,
    InvalidDuration,
    InvalidActor,
    InvalidReason,
    InvalidDependencies,
    TooManyAttempts,
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::InvalidState => "task state does not allow this operation",
            Self::StaleLease => "current task lease is required",
            Self::ClaimHeld => "task is already claimed",
            Self::ClaimAssigned => "task is assigned to a different actor",
            Self::ClaimWaiting => "task is waiting for dependencies",
            Self::ClaimBlocked => "task is blocked",
            Self::ClaimFinished => "task is finished",
            Self::InvalidDuration => "lease must extend to a representable future time",
            Self::InvalidActor => "actor is required",
            Self::InvalidReason => "reason is required",
            Self::InvalidDependencies => "invalid task dependencies",
            Self::TooManyAttempts => "task attempt counter exhausted",
        };
        f.write_str(message)
    }
}

impl std::error::Error for TaskError {}

impl Task {
    pub(crate) fn start_vercel(start: &VercelTaskStart) -> Result<Self, TaskError> {
        if !start.completed.is_subset(&start.needs) {
            return Err(TaskError::InvalidDependencies);
        }
        let mut task = Self::create(start.needs.clone());
        task.completed_needs.clone_from(&start.completed);
        task.assignee.clone_from(&start.assignee);
        Ok(task)
    }

    pub fn create(needs: BTreeSet<String>) -> Self {
        Self {
            lease_is_workload: None,
            completion: None,
            claim_token_hash: None,
            result: None,
            cancel_reason: None,
            block_kind: None,
            status: if needs.is_empty() {
                TaskStatus::Ready
            } else {
                TaskStatus::Created
            },
            attempts: 0,
            workload_only: false,
            assignee: None,
            needs,
            completed_needs: BTreeSet::new(),
        }
    }

    pub fn status(&self) -> &TaskStatus {
        &self.status
    }

    pub fn queue_state_at(&self, now_ms: u64) -> &'static str {
        match self.status() {
            TaskStatus::Created => "waiting",
            TaskStatus::Claimed { lease } if now_ms >= lease.expires_at_ms => {
                if self.needs() == self.completed_needs() {
                    "ready"
                } else {
                    "waiting"
                }
            }
            status => status.as_str(),
        }
    }

    pub fn attempts(&self) -> u64 {
        self.attempts
    }
    pub fn workload_only(&self) -> bool {
        self.workload_only
    }
    pub(crate) fn bind_workload(&mut self, assignee: &str) -> Result<bool, TaskError> {
        if self.workload_only && self.assignee() == Some(assignee) {
            return Ok(false);
        }
        if self.status.terminal() || matches!(self.status, TaskStatus::Claimed { .. }) {
            return Err(TaskError::InvalidState);
        }
        self.assignee = Some(assignee.to_owned());
        self.workload_only = true;
        Ok(true)
    }
    pub fn assignee(&self) -> Option<&str> {
        self.assignee.as_deref()
    }
    pub fn can_claim(&self, actor: &str) -> bool {
        self.status == TaskStatus::Ready && self.assignee().is_none_or(|assignee| assignee == actor)
    }

    pub fn can_edit_needs(&self) -> bool {
        matches!(
            self.status,
            TaskStatus::Created | TaskStatus::Ready | TaskStatus::Blocked { .. }
        )
    }

    pub fn can_manage_native_lease(&self, actor: &str, now_ms: u64) -> bool {
        match &self.status {
            TaskStatus::Claimed { lease } => self.require_lease(actor, lease.epoch, now_ms, None).is_ok(),
            _ => false,
        }
    }

    pub fn needs(&self) -> &BTreeSet<String> {
        &self.needs
    }

    pub fn completed_needs(&self) -> &BTreeSet<String> {
        &self.completed_needs
    }

    pub fn result(&self) -> Option<&str> {
        self.result.as_deref()
    }

    pub fn reason(&self) -> Option<&str> {
        match &self.status {
            TaskStatus::Failed { reason } => Some(reason),
            TaskStatus::Canceled => self.cancel_reason.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn redact_claim_token_hash(&mut self) {
        self.claim_token_hash = None;
    }

    pub fn vercel_claim(&self, token_hash: &ClaimTokenHash, now_ms: u64) -> Option<&Lease> {
        match &self.status {
            TaskStatus::Claimed { lease }
                if lease.expires_at_ms > now_ms
                    && self
                        .claim_token_hash
                        .as_ref()
                        .is_some_and(|stored| stored.matches(token_hash)) =>
            {
                Some(lease)
            }
            _ => None,
        }
    }

    fn require_lease(
        &self,
        actor: &str,
        epoch: u64,
        now_ms: u64,
        token_hash: Option<&ClaimTokenHash>,
    ) -> Result<&Lease, TaskError> {
        if let Some(token_hash) = token_hash {
            return self
                .vercel_claim(token_hash, now_ms)
                .filter(|lease| lease.epoch == epoch)
                .ok_or(TaskError::StaleLease);
        }
        match &self.status {
            TaskStatus::Claimed { lease } if self.claim_token_hash.is_none() && lease.held_by(actor, epoch, now_ms) => {
                Ok(lease)
            }
            _ => Err(TaskError::StaleLease),
        }
    }

    pub fn decide(&self, command: &TaskCommand, actor: &str, now_ms: u64) -> Result<Vec<TaskEvent>, TaskError> {
        self.decide_command(command, actor, now_ms, None)
    }

    fn decide_command(
        &self,
        command: &TaskCommand,
        actor: &str,
        now_ms: u64,
        token_hash: Option<&ClaimTokenHash>,
    ) -> Result<Vec<TaskEvent>, TaskError> {
        use TaskCommand as C;
        use TaskEvent as E;
        use TaskStatus as S;
        if actor.trim().is_empty() {
            return Err(TaskError::InvalidActor);
        }
        let deadline = |duration: u64| {
            now_ms
                .checked_add(duration)
                .filter(|end| *end > now_ms)
                .ok_or(TaskError::InvalidDuration)
        };
        let event = match command {
            C::Claim { lease_ms } if self.can_claim(actor) => E::Claimed {
                lease: Lease {
                    holder: actor.to_owned(),
                    epoch: self.attempts.checked_add(1).ok_or(TaskError::TooManyAttempts)?,
                    expires_at_ms: deadline(*lease_ms)?,
                },
            },
            C::Renew { epoch, lease_ms } => {
                let current = self.require_lease(actor, *epoch, now_ms, token_hash)?;
                let expires_at_ms = deadline(*lease_ms)?;
                if token_hash.is_none() && expires_at_ms <= current.expires_at_ms {
                    return Err(TaskError::InvalidDuration);
                }
                E::Renewed { expires_at_ms }
            }
            C::Release { epoch } => {
                self.require_lease(actor, *epoch, now_ms, token_hash)?;
                E::Released
            }
            C::Complete { epoch } | C::FinishReview { epoch, .. } => {
                self.require_lease(actor, *epoch, now_ms, token_hash)?;
                E::Completed
            }
            C::Fail { epoch, reason: text } => {
                self.require_lease(actor, *epoch, now_ms, token_hash)?;
                E::Failed {
                    reason: checked_reason(text)?,
                }
            }
            C::Block { epoch, reason: text } if matches!(self.status, S::Ready | S::Created | S::Claimed { .. }) => {
                match epoch {
                    Some(epoch) => {
                        self.require_lease(actor, *epoch, now_ms, token_hash)?;
                    }
                    None if matches!(self.status, S::Claimed { .. }) => {
                        return Err(TaskError::StaleLease);
                    }
                    None => {}
                }
                E::Blocked {
                    reason: checked_reason(text)?,
                }
            }
            C::Unblock if matches!(self.status, S::Blocked { .. }) => E::Unblocked,
            C::Cancel if !self.status.terminal() => E::Canceled,
            C::Reopen if self.status.terminal() => E::Reopened,
            C::Assign { assignee } => {
                if assignee.as_deref().is_some_and(|name| name.trim().is_empty()) {
                    return Err(TaskError::InvalidActor);
                }
                if self.assignee == *assignee {
                    return Ok(vec![]);
                }
                E::Assigned {
                    assignee: assignee.clone(),
                }
            }
            C::SetNeeds { needs, completed } if self.can_edit_needs() => {
                if !completed.is_subset(needs) {
                    return Err(TaskError::InvalidDependencies);
                }
                if self.needs == *needs && self.completed_needs == *completed {
                    return Ok(vec![]);
                }
                E::NeedsChanged {
                    needs: needs.clone(),
                    completed: completed.clone(),
                }
            }
            C::DependencyChanged { dependency, completed } => {
                if !self.needs.contains(dependency) || self.completed_needs.contains(dependency) == *completed {
                    return Ok(vec![]);
                }
                let mut satisfied = self.completed_needs.clone();
                if *completed {
                    satisfied.insert(dependency.clone());
                } else {
                    satisfied.remove(dependency);
                }
                E::NeedsChanged {
                    needs: self.needs.clone(),
                    completed: satisfied,
                }
            }
            C::Expire { epoch } => match &self.status {
                S::Claimed { lease } if lease.epoch == *epoch && lease.expires_at_ms <= now_ms => E::Expired,
                _ => return Ok(vec![]),
            },
            _ => return Err(TaskError::InvalidState),
        };
        let mut projected = self.clone();
        projected.apply(&event);
        let ready = projected.status == S::Created && projected.needs == projected.completed_needs;
        let mut events = vec![event];
        if ready {
            events.push(E::Ready);
        }
        Ok(events)
    }

    pub(crate) fn decide_vercel(
        &self,
        action: &VercelTaskCommand,
        actor: &str,
        now_ms: u64,
    ) -> Result<(TaskCommand, Vec<TaskEvent>), TaskError> {
        use VercelTaskCommand as C;
        let (command, token_hash) = match action {
            C::Block { reason, proof, .. } => {
                if let Some(proof) = proof {
                    self.require_lease(actor, proof.epoch, now_ms, Some(&proof.token_hash))?;
                } else {
                    match &self.status {
                        TaskStatus::Claimed { lease } if lease.expires_at_ms > now_ms => {
                            return Err(TaskError::ClaimHeld);
                        }
                        TaskStatus::Blocked { .. } => return Err(TaskError::ClaimBlocked),
                        status if status.terminal() => return Err(TaskError::ClaimFinished),
                        _ => (),
                    }
                }
                let reason = checked_reason(reason)?;
                let command = TaskCommand::Block {
                    epoch: proof.as_ref().map(|proof| proof.epoch),
                    reason: reason.clone(),
                };
                return Ok((command, vec![TaskEvent::Blocked { reason }]));
            }
            C::Unblock => {
                let command = TaskCommand::Unblock;
                let events = match self.status {
                    TaskStatus::Blocked { .. } if self.needs.is_empty() => {
                        vec![TaskEvent::Unblocked]
                    }
                    TaskStatus::Blocked { .. } => self.decide(&command, actor, now_ms)?,
                    _ if self.status.terminal() => return Err(TaskError::ClaimFinished),
                    _ => Vec::new(),
                };
                return Ok((command, events));
            }
            C::Assign { assignee } => {
                if self.status.terminal() {
                    return Err(TaskError::ClaimFinished);
                }
                if self.workload_only {
                    return Err(TaskError::InvalidState);
                }
                let command = TaskCommand::Assign {
                    assignee: assignee.clone(),
                };
                let events = self.decide(&command, actor, now_ms)?;
                return Ok((command, events));
            }
            C::SetNeeds { needs, completed } => {
                if self.status.terminal() {
                    return Err(TaskError::ClaimFinished);
                }
                let expired = match &self.status {
                    TaskStatus::Claimed { lease } if lease.expires_at_ms > now_ms => {
                        return Err(TaskError::ClaimHeld);
                    }
                    TaskStatus::Claimed { .. } => true,
                    _ => false,
                };
                if !completed.is_subset(needs) {
                    return Err(TaskError::InvalidDependencies);
                }
                let command = TaskCommand::SetNeeds {
                    needs: needs.clone(),
                    completed: completed.clone(),
                };
                if self.needs == *needs {
                    return Ok((command, Vec::new()));
                }
                let mut events = Vec::new();
                if expired {
                    events.push(TaskEvent::Expired);
                }
                events.push(TaskEvent::NeedsChanged {
                    needs: needs.clone(),
                    completed: completed.clone(),
                });
                if !needs.is_empty() && needs == completed && !matches!(self.status, TaskStatus::Blocked { .. }) {
                    events.push(TaskEvent::Ready);
                }
                return Ok((command, events));
            }
            C::Cancel { reason } => {
                if matches!(self.status, TaskStatus::Completed | TaskStatus::Canceled) {
                    return Err(TaskError::ClaimFinished);
                }
                if reason.trim().is_empty() {
                    return Err(TaskError::InvalidReason);
                }
                return Ok((TaskCommand::Cancel, vec![TaskEvent::Canceled]));
            }
            C::Reopen => {
                let command = TaskCommand::Reopen;
                let events = match self.status {
                    TaskStatus::Failed { .. } => self.decide(&command, actor, now_ms)?,
                    TaskStatus::Canceled | TaskStatus::Completed => {
                        return Err(TaskError::ClaimFinished);
                    }
                    _ => Vec::new(),
                };
                return Ok((command, events));
            }
            C::Claim {
                lease_ms, token_hash, ..
            } => {
                if self.vercel_claim(token_hash, now_ms).is_some() {
                    return Err(TaskError::ClaimHeld);
                }
                let mut events = match &self.status {
                    TaskStatus::Created => return Err(TaskError::ClaimWaiting),
                    TaskStatus::Blocked { .. } => return Err(TaskError::ClaimBlocked),
                    status if status.terminal() => return Err(TaskError::ClaimFinished),
                    _ if self.assignee().is_some_and(|assignee| assignee != actor) => {
                        return Err(TaskError::ClaimAssigned);
                    }
                    TaskStatus::Claimed { lease } if lease.expires_at_ms > now_ms => {
                        return Err(TaskError::ClaimHeld);
                    }
                    TaskStatus::Claimed { lease } => {
                        self.decide(&TaskCommand::Expire { epoch: lease.epoch }, actor, now_ms)?
                    }
                    _ => Vec::new(),
                };
                let mut ready = self.clone();
                for event in &events {
                    ready.apply(event);
                }
                if ready.status == TaskStatus::Created {
                    return Err(TaskError::ClaimWaiting);
                }
                let command = TaskCommand::Claim { lease_ms: *lease_ms };
                events.extend(ready.decide(&command, actor, now_ms)?);
                return Ok((command, events));
            }
            C::Renew {
                epoch,
                token_hash,
                lease_ms,
            } => (
                TaskCommand::Renew {
                    epoch: *epoch,
                    lease_ms: *lease_ms,
                },
                token_hash,
            ),
            C::Release { epoch, token_hash } => (TaskCommand::Release { epoch: *epoch }, token_hash),
            C::Complete { epoch, token_hash, .. } => (TaskCommand::Complete { epoch: *epoch }, token_hash),
            C::Fail {
                epoch,
                token_hash,
                reason,
            } => (
                TaskCommand::Fail {
                    epoch: *epoch,
                    reason: reason.clone(),
                },
                token_hash,
            ),
        };
        let events = self.decide_command(&command, actor, now_ms, Some(token_hash))?;
        Ok((command, events))
    }

    pub(crate) fn apply_vercel_metadata(&mut self, action: &VercelTaskCommand, event: &TaskEvent) {
        match (action, event) {
            (VercelTaskCommand::Claim { token_hash, .. }, TaskEvent::Claimed { .. }) => {
                self.claim_token_hash = Some(token_hash.clone())
            }
            (VercelTaskCommand::Complete { result, .. }, TaskEvent::Completed) => self.result.clone_from(result),
            (VercelTaskCommand::Cancel { reason }, TaskEvent::Canceled) => {
                self.cancel_reason = Some(reason.clone());
            }
            (VercelTaskCommand::Block { kind, .. }, TaskEvent::Blocked { .. }) => {
                self.block_kind.clone_from(kind);
            }
            (VercelTaskCommand::Unblock, TaskEvent::Unblocked) if self.needs.is_empty() => {
                self.status = TaskStatus::Ready;
            }
            (VercelTaskCommand::SetNeeds { .. }, TaskEvent::Expired) => {
                self.status = TaskStatus::Ready;
            }
            (VercelTaskCommand::SetNeeds { .. }, TaskEvent::NeedsChanged { needs, .. })
                if !matches!(self.status, TaskStatus::Blocked { .. }) =>
            {
                self.status = if needs.is_empty() {
                    TaskStatus::Ready
                } else {
                    TaskStatus::Created
                };
            }
            _ => {}
        }
    }

    pub fn block_kind(&self) -> Option<&str> {
        self.block_kind.as_deref()
    }

    pub(crate) fn hold_after_edit(&mut self) -> Option<TaskEvent> {
        if !matches!(
            self.status,
            TaskStatus::Created | TaskStatus::Ready | TaskStatus::Claimed { .. }
        ) {
            return None;
        }
        let held = TaskEvent::Blocked {
            reason: "its text was edited by someone who does not own the task".into(),
        };
        self.apply(&held);
        self.block_kind = Some("edited".into());
        self.lease_is_workload = None;
        self.completion = None;
        Some(held)
    }

    pub fn apply(&mut self, event: &TaskEvent) {
        use TaskEvent as E;
        use TaskStatus as S;
        match event {
            E::Ready => self.status = S::Ready,
            E::Claimed { lease } => {
                self.claim_token_hash = None;
                self.attempts = lease.epoch;
                self.status = S::Claimed { lease: lease.clone() };
            }
            E::Renewed { expires_at_ms } => {
                if let S::Claimed { lease } = &mut self.status {
                    lease.expires_at_ms = *expires_at_ms;
                }
            }
            E::Released | E::Expired | E::Unblocked | E::Reopened => {
                self.result = None;
                self.cancel_reason = None;
                self.status = if matches!(event, E::Released | E::Expired) && self.claim_token_hash.is_some() {
                    S::Ready
                } else {
                    S::Created
                };
            }
            E::Completed => self.status = S::Completed,
            E::Failed { reason } => self.status = S::Failed { reason: reason.clone() },
            E::Blocked { reason } => {
                self.block_kind = None;
                self.status = S::Blocked { reason: reason.clone() }
            }
            E::Canceled => self.status = S::Canceled,
            E::Assigned { assignee } => {
                self.workload_only = false;
                self.assignee.clone_from(assignee)
            }
            E::NeedsChanged { needs, completed } => {
                self.needs.clone_from(needs);
                self.completed_needs.clone_from(completed);
                if self.status == S::Ready && self.needs != self.completed_needs {
                    self.status = S::Created;
                }
            }
        }
        if !matches!(self.status, S::Claimed { .. }) {
            self.claim_token_hash = None;
        }
        if !matches!(self.status, S::Blocked { .. }) {
            self.block_kind = None;
        }
    }
}

fn checked_reason(text: &str) -> Result<String, TaskError> {
    if text.trim().is_empty() {
        return Err(TaskError::InvalidReason);
    }
    Ok(text.to_owned())
}

pub fn valid_vercel_assignee(owner: &str, assignee: &str) -> bool {
    let owner = owner.split_once('+').map_or(owner, |(principal, _)| principal);
    let Some((principal, profile)) = assignee.split_once('+') else {
        return false;
    };
    let mut bytes = profile.bytes();
    principal == owner
        && assignee.encode_utf16().count() <= 256
        && profile.len() <= 32
        && bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Validate against the board's task graph before accepting a change to `needs`.
pub fn validate_dependencies(
    task_id: &str,
    proposed: &BTreeSet<String>,
    graph: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), TaskError> {
    let mut pending: Vec<&String> = proposed.iter().collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if id == task_id {
            return Err(TaskError::InvalidDependencies);
        }
        if seen.insert(id) {
            pending.extend(graph.get(id).ok_or(TaskError::InvalidDependencies)?);
        }
    }
    Ok(())
}

pub struct ReadyCandidate<'a> {
    pub thread_id: &'a str,
    pub task: &'a Task,
    pub labels: &'a BTreeMap<String, String>,
}

/// Candidates come from one channel's ready projection in oldest-ready order.
pub fn claim_candidates<'a>(
    candidates: impl IntoIterator<Item = ReadyCandidate<'a>>,
    actor: &str,
    required_labels: &BTreeMap<String, String>,
    scan_limit: usize,
) -> Vec<&'a str> {
    let mut preferred = Vec::new();
    let mut others = Vec::new();
    for candidate in candidates.into_iter().take(scan_limit) {
        if candidate.task.status() != &TaskStatus::Ready
            || !required_labels.iter().all(|(k, v)| candidate.labels.get(k) == Some(v))
        {
            continue;
        }
        if candidate.task.assignee() == Some(actor) {
            preferred.push(candidate.thread_id);
        } else if candidate.task.assignee().is_none() {
            others.push(candidate.thread_id);
        }
    }
    preferred.extend(others);
    preferred
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(task: &mut Task, command: TaskCommand, actor: &str, now: u64) -> Vec<TaskEvent> {
        let events = task.decide(&command, actor, now).unwrap();
        for event in &events {
            task.apply(event);
        }
        events
    }

    #[test]
    fn holder_loses_lease_at_its_deadline() {
        let lease = Lease {
            holder: "worker".into(),
            epoch: 1,
            expires_at_ms: 20,
        };
        assert!(lease.held_by("worker", 1, 19));
        assert!(!lease.held_by("worker", 1, 20));
    }

    #[test]
    fn expiry_and_renewal_are_fenced_by_attempt_and_deadline() {
        let mut task = Task::create(BTreeSet::new());
        apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 100);
        assert_eq!(
            task.decide(&TaskCommand::Claim { lease_ms: 10 }, "bea", 101),
            Err(TaskError::InvalidState)
        );
        assert_eq!(
            task.decide(&TaskCommand::Complete { epoch: 1 }, "bea", 101),
            Err(TaskError::StaleLease)
        );
        apply(&mut task, TaskCommand::Renew { epoch: 1, lease_ms: 20 }, "ada", 105);
        assert!(apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 110).is_empty());
        assert_eq!(
            task.decide(&TaskCommand::Complete { epoch: 1 }, "ada", 125),
            Err(TaskError::StaleLease)
        );
        assert_eq!(
            apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 125),
            vec![TaskEvent::Expired, TaskEvent::Ready]
        );
        assert_eq!(
            task.decide(
                &TaskCommand::Block {
                    epoch: Some(1),
                    reason: "late".into()
                },
                "ada",
                126
            ),
            Err(TaskError::StaleLease)
        );
        apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 130);
        assert_eq!(task.attempts(), 2);
        assert!(apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 140).is_empty());
        assert_eq!(
            task.decide(&TaskCommand::Release { epoch: 1 }, "ada", 131),
            Err(TaskError::StaleLease)
        );
    }

    #[test]
    fn failed_work_only_becomes_ready_after_explicit_reopen() {
        let mut task = Task::create(BTreeSet::new());
        apply(&mut task, TaskCommand::Claim { lease_ms: 10 }, "ada", 0);
        apply(
            &mut task,
            TaskCommand::Fail {
                epoch: 1,
                reason: "compilation failed".into(),
            },
            "ada",
            1,
        );
        assert!(apply(&mut task, TaskCommand::Expire { epoch: 1 }, "timer", 30).is_empty());
        assert_eq!(task.status().as_str(), "failed");
        assert_eq!(
            task.decide(&TaskCommand::Claim { lease_ms: 10 }, "ada", 31),
            Err(TaskError::InvalidState)
        );
        assert_eq!(
            apply(&mut task, TaskCommand::Reopen, "ada", 32),
            vec![TaskEvent::Reopened, TaskEvent::Ready]
        );
    }

    #[test]
    fn dependency_replay_preserves_blocks_and_ignores_duplicates() {
        let mut task = Task::create(BTreeSet::from(["work".into()]));
        assert_eq!(task.status(), &TaskStatus::Created);
        apply(
            &mut task,
            TaskCommand::Block {
                epoch: None,
                reason: "holiday".into(),
            },
            "ada",
            1,
        );
        let completed = TaskCommand::DependencyChanged {
            dependency: "work".into(),
            completed: true,
        };
        assert_eq!(apply(&mut task, completed.clone(), "reactor", 2).len(), 1);
        assert!(apply(&mut task, completed, "reactor", 3).is_empty());
        assert_eq!(task.status().as_str(), "blocked");
        assert_eq!(
            apply(&mut task, TaskCommand::Unblock, "ada", 4),
            vec![TaskEvent::Unblocked, TaskEvent::Ready]
        );
        apply(
            &mut task,
            TaskCommand::DependencyChanged {
                dependency: "work".into(),
                completed: false,
            },
            "reactor",
            5,
        );
        assert_eq!(task.status(), &TaskStatus::Created);
    }

    #[test]
    fn graph_rejects_unknown_and_transitively_circular_dependencies() {
        let graph = BTreeMap::from([
            ("a".into(), BTreeSet::from(["b".into()])),
            ("b".into(), BTreeSet::from(["c".into()])),
            ("c".into(), BTreeSet::new()),
        ]);
        assert!(validate_dependencies("d", &BTreeSet::from(["a".into()]), &graph).is_ok());
        assert_eq!(
            validate_dependencies("c", &BTreeSet::from(["a".into()]), &graph),
            Err(TaskError::InvalidDependencies)
        );
        assert_eq!(
            validate_dependencies("d", &BTreeSet::from(["unknown".into()]), &graph),
            Err(TaskError::InvalidDependencies)
        );
    }

    #[test]
    fn claim_candidates_prefer_assignments_preserve_age_and_limit_scan() {
        let unassigned = Task::create(BTreeSet::new());
        let mut assigned = unassigned.clone();
        apply(
            &mut assigned,
            TaskCommand::Assign {
                assignee: Some("ada".into()),
            },
            "ada",
            0,
        );
        let matching = BTreeMap::from([("team".into(), "a".into())]);
        let missing = BTreeMap::new();
        let items = [
            ("old", &unassigned, &matching),
            ("skip", &assigned, &missing),
            ("mine", &assigned, &matching),
            ("new", &unassigned, &matching),
            ("beyond-limit", &assigned, &matching),
        ]
        .map(|(thread_id, task, labels)| ReadyCandidate {
            thread_id,
            task,
            labels,
        });
        assert_eq!(claim_candidates(items, "ada", &matching, 4), vec!["mine", "old", "new"]);
    }
}
