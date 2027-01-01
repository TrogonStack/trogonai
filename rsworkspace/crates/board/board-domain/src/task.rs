use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
pub use trogonai_board_threads_proto::threads::v1::{
    Lease, Task, TaskEvent, TaskStatus, WorkCompletion, WorkDisposition,
};
pub use trogonai_board_threads_proto::threads::{TaskEventCase, TaskStatusCase, v1};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimTokenHash([u8; 32]);

impl ClaimTokenHash {
    pub fn from_secret(token: &str) -> Self {
        Self(Sha256::digest(token.as_bytes()).into())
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

fn lease_deadline(now_ms: u64, duration: u64) -> Result<u64, TaskError> {
    now_ms
        .checked_add(duration)
        .filter(|end| *end > now_ms)
        .ok_or(TaskError::InvalidDuration)
}

impl VercelTaskStart {
    /// A new task has no earlier lease or attempt to recover.
    pub(crate) fn initial_claim<'a>(&'a self, actor: &'a str) -> Result<Option<InitialClaim<'a>>, TaskError> {
        let Some(claim) = &self.claim else {
            return Ok(None);
        };
        if self.needs != self.completed {
            return Err(TaskError::ClaimWaiting);
        }
        if self.assignee.as_deref().is_some_and(|assignee| assignee != actor) {
            return Err(TaskError::ClaimAssigned);
        }
        Ok(Some(InitialClaim {
            actor,
            token_hash: &claim.token_hash,
            expires_at_ms: lease_deadline(claim.now_ms, claim.lease_ms)?,
        }))
    }
}

pub(crate) struct InitialClaim<'a> {
    actor: &'a str,
    token_hash: &'a ClaimTokenHash,
    expires_at_ms: u64,
}

impl InitialClaim<'_> {
    pub(crate) fn apply(self, task: &mut Task) -> TaskEvent {
        let event = claimed_event(Lease {
            holder: self.actor.to_owned(),
            epoch: 1,
            expires_at_ms: self.expires_at_ms,
        });
        task.apply(&event);
        task.claim_token_hash = Some(self.token_hash.0.to_vec());
        event
    }
}

pub trait LeaseExt {
    fn held_by(&self, actor: &str, epoch: u64, now_ms: u64) -> bool;
}

impl LeaseExt for Lease {
    fn held_by(&self, actor: &str, epoch: u64, now_ms: u64) -> bool {
        self.holder == actor && self.epoch == epoch && now_ms < self.expires_at_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TaskError {
    #[error("task state does not allow this operation")]
    InvalidState,
    #[error("current task lease is required")]
    StaleLease,
    #[error("task is already claimed")]
    ClaimHeld,
    #[error("task is assigned to a different actor")]
    ClaimAssigned,
    #[error("task is waiting for dependencies")]
    ClaimWaiting,
    #[error("task is blocked")]
    ClaimBlocked,
    #[error("task is finished")]
    ClaimFinished,
    #[error("lease must extend to a representable future time")]
    InvalidDuration,
    #[error("actor is required")]
    InvalidActor,
    #[error("reason is required")]
    InvalidReason,
    #[error("session must be 1 to 255 bytes without control characters")]
    InvalidSession,
    #[error("permission request identity is invalid")]
    InvalidPermission,
    #[error("permission request is already waiting for a response")]
    PermissionPending,
    #[error("permission response does not match the pending request")]
    PermissionMismatch,
    #[error("permission option is not offered by the pending request")]
    PermissionOption,
    #[error("invalid task dependencies")]
    InvalidDependencies,
    #[error("task attempt counter exhausted")]
    TooManyAttempts,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    CompleteWithReply {
        epoch: u64,
        id: String,
        markdown: String,
    },
    FinishReview {
        epoch: u64,
        accepted: bool,
    },
    Fail {
        epoch: u64,
        reason: String,
    },
    /// Name the session the held task's work runs in, so a later claimant can
    /// continue it.
    RecordSession {
        epoch: u64,
        session: String,
    },
    RequestPermission {
        request_id: String,
        expires_at_ms: u64,
        epoch: u64,
        session: String,
        tool_call: String,
        options: Vec<v1::TaskPermissionOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation: Option<String>,
    },
    AnswerPermission {
        request_id: String,
        epoch: u64,
        session: String,
        tool_call: String,
        option_id: String,
        cancelled: bool,
    },
    ClearPermission {
        request_id: String,
        epoch: u64,
        session: String,
        tool_call: String,
    },
    RecordLiveRun {
        epoch: u64,
        session: String,
        live_run: v1::TaskLiveRun,
    },
    ClearLiveRun {
        epoch: u64,
        session: String,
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
        #[serde(default)]
        observed_position: u64,
    },
    Expire {
        epoch: u64,
    },
}

impl Eq for TaskCommand {}

impl TaskCommand {
    /// The epoch for commands that require the caller to hold the lease.
    /// A reviewer proves the request still belongs to a live lease separately.
    pub fn lease_epoch(&self) -> Option<u64> {
        match self {
            TaskCommand::Renew { epoch, .. }
            | TaskCommand::Release { epoch }
            | TaskCommand::Complete { epoch }
            | TaskCommand::CompleteWithReply { epoch, .. }
            | TaskCommand::FinishReview { epoch, .. }
            | TaskCommand::Fail { epoch, .. }
            | TaskCommand::RecordSession { epoch, .. }
            | TaskCommand::RequestPermission { epoch, .. }
            | TaskCommand::ClearPermission { epoch, .. }
            | TaskCommand::RecordLiveRun { epoch, .. }
            | TaskCommand::ClearLiveRun { epoch, .. } => Some(*epoch),
            TaskCommand::Block { epoch, .. } => *epoch,
            // Expire fences on the epoch but is the timer's, not the holder's.
            TaskCommand::Claim { .. }
            | TaskCommand::AnswerPermission { .. }
            | TaskCommand::Unblock
            | TaskCommand::Cancel
            | TaskCommand::Reopen
            | TaskCommand::Assign { .. }
            | TaskCommand::SetNeeds { .. }
            | TaskCommand::DependencyChanged { .. }
            | TaskCommand::Expire { .. } => None,
        }
    }
}

pub trait TaskExt {
    fn create(needs: BTreeSet<String>) -> Self;
    fn status(&self) -> &TaskStatus;
    fn queue_state_at(&self, now_ms: u64) -> &'static str;
    fn attempts(&self) -> u64;
    fn workload_only(&self) -> bool;
    fn bind_workload(&mut self, assignee: &str) -> Result<bool, TaskError>;
    fn assignee(&self) -> Option<&str>;
    fn can_claim(&self, actor: &str) -> bool;
    fn can_edit_needs(&self) -> bool;
    fn can_manage_native_lease(&self, actor: &str, now_ms: u64) -> bool;
    fn needs(&self) -> &[String];
    fn completed_needs(&self) -> &[String];
    fn result(&self) -> Option<&str>;
    fn reason(&self) -> Option<&str>;
    /// The session the task's work runs in, as a claim holder last recorded it.
    fn session(&self) -> Option<&str>;
    fn permission(&self) -> Option<&v1::TaskPermission>;
    fn live_run(&self) -> Option<&v1::TaskLiveRun>;
    fn redact_claim_token_hash(&mut self);
    fn vercel_claim(&self, token_hash: &ClaimTokenHash, now_ms: u64) -> Option<&Lease>;
    fn decide(&self, command: &TaskCommand, actor: &str, now_ms: u64) -> Result<Vec<TaskEvent>, TaskError>;
    fn decide_vercel(
        &self,
        action: &VercelTaskCommand,
        actor: &str,
        now_ms: u64,
    ) -> Result<(TaskCommand, Vec<TaskEvent>), TaskError>;
    fn apply_vercel_metadata(&mut self, action: &VercelTaskCommand, event: &TaskEvent);
    fn block_kind(&self) -> Option<&str>;
    fn hold_after_edit(&mut self) -> Option<TaskEvent>;
    fn apply(&mut self, event: &TaskEvent);
    #[doc(hidden)]
    fn decide_command(
        &self,
        command: &TaskCommand,
        actor: &str,
        now_ms: u64,
        token_hash: Option<&ClaimTokenHash>,
    ) -> Result<Vec<TaskEvent>, TaskError>;
}

pub trait TaskStatusExt {
    fn as_str(&self) -> &'static str;
    fn terminal(&self) -> bool;
}

impl TaskStatusExt for TaskStatus {
    fn as_str(&self) -> &'static str {
        task_status_as_str(self)
    }

    fn terminal(&self) -> bool {
        task_status_terminal(self)
    }
}

impl TaskExt for Task {
    fn create(needs: BTreeSet<String>) -> Self {
        let status = if needs.is_empty() {
            ready_status()
        } else {
            created_status()
        };
        Self {
            lease_is_workload: None,
            completion: Default::default(),
            claim_token_hash: None,
            result: None,
            cancel_reason: None,
            block_kind: None,
            session: None,
            permission_request_ids: Vec::new(),
            permission: Default::default(),
            live_run: Default::default(),
            status: status.into(),
            attempts: 0,
            workload_only: false,
            assignee: None,
            needs: string_set(needs).into(),
            completed_needs: string_set(BTreeSet::new()).into(),
            observed_positions: Default::default(),
        }
    }

    fn status(&self) -> &TaskStatus {
        self.status
            .as_option()
            .unwrap_or(&crate::constants::DEFAULT_TASK_STATUS)
    }

    fn queue_state_at(&self, now_ms: u64) -> &'static str {
        match status_case(self.status()) {
            Some(TaskStatusCase::Created(_)) => "waiting",
            Some(TaskStatusCase::Claimed(claimed))
                if now_ms >= claimed.lease.as_option().map_or(0, |lease| lease.expires_at_ms) =>
            {
                if self.needs() == self.completed_needs() {
                    "ready"
                } else {
                    "waiting"
                }
            }
            _ => task_status_as_str(self.status()),
        }
    }

    fn attempts(&self) -> u64 {
        self.attempts
    }

    fn workload_only(&self) -> bool {
        self.workload_only
    }

    fn bind_workload(&mut self, assignee: &str) -> Result<bool, TaskError> {
        if self.workload_only && self.assignee() == Some(assignee) {
            return Ok(false);
        }
        if task_status_terminal(self.status()) || matches!(status_case(self.status()), Some(TaskStatusCase::Claimed(_)))
        {
            return Err(TaskError::InvalidState);
        }
        self.assignee = Some(assignee.to_owned());
        self.workload_only = true;
        Ok(true)
    }

    fn assignee(&self) -> Option<&str> {
        self.assignee.as_deref()
    }

    fn can_claim(&self, actor: &str) -> bool {
        matches!(status_case(self.status()), Some(TaskStatusCase::Ready(_)))
            && self.assignee().is_none_or(|assignee| assignee == actor)
    }

    fn can_edit_needs(&self) -> bool {
        matches!(
            status_case(self.status()),
            Some(TaskStatusCase::Created(_) | TaskStatusCase::Ready(_) | TaskStatusCase::Blocked(_))
        )
    }

    fn can_manage_native_lease(&self, actor: &str, now_ms: u64) -> bool {
        match status_case(self.status()) {
            Some(TaskStatusCase::Claimed(claimed)) => claimed
                .lease
                .as_option()
                .is_some_and(|lease| require_lease(self, actor, lease.epoch, now_ms, None).is_ok()),
            _ => false,
        }
    }

    fn needs(&self) -> &[String] {
        self.needs.as_option().map_or(&[], |needs| &needs.values)
    }

    fn completed_needs(&self) -> &[String] {
        self.completed_needs.as_option().map_or(&[], |needs| &needs.values)
    }

    fn result(&self) -> Option<&str> {
        self.result.as_deref()
    }

    fn reason(&self) -> Option<&str> {
        match status_case(self.status()) {
            Some(TaskStatusCase::Failed(failed)) => Some(&failed.reason),
            Some(TaskStatusCase::Canceled(_)) => self.cancel_reason.as_deref(),
            _ => None,
        }
    }

    fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    fn permission(&self) -> Option<&v1::TaskPermission> {
        self.permission.as_option()
    }

    fn live_run(&self) -> Option<&v1::TaskLiveRun> {
        self.live_run.as_option()
    }

    fn redact_claim_token_hash(&mut self) {
        self.claim_token_hash = None;
    }

    fn vercel_claim(&self, token_hash: &ClaimTokenHash, now_ms: u64) -> Option<&Lease> {
        match status_case(self.status()) {
            Some(TaskStatusCase::Claimed(claimed))
                if claimed
                    .lease
                    .as_option()
                    .is_some_and(|lease| lease.expires_at_ms > now_ms)
                    && self
                        .claim_token_hash
                        .as_deref()
                        .is_some_and(|stored| stored.ct_eq(token_hash.0.as_slice()).into()) =>
            {
                claimed.lease.as_option()
            }
            _ => None,
        }
    }

    fn decide(&self, command: &TaskCommand, actor: &str, now_ms: u64) -> Result<Vec<TaskEvent>, TaskError> {
        self.decide_command(command, actor, now_ms, None)
    }

    fn decide_vercel(
        &self,
        action: &VercelTaskCommand,
        actor: &str,
        now_ms: u64,
    ) -> Result<(TaskCommand, Vec<TaskEvent>), TaskError> {
        let (command, token_hash) = match action {
            VercelTaskCommand::Block { reason, proof, .. } => {
                if let Some(proof) = proof {
                    require_lease(self, actor, proof.epoch, now_ms, Some(&proof.token_hash))?;
                } else {
                    match status_case(self.status()) {
                        Some(TaskStatusCase::Claimed(claimed))
                            if claimed
                                .lease
                                .as_option()
                                .is_some_and(|lease| lease.expires_at_ms > now_ms) =>
                        {
                            return Err(TaskError::ClaimHeld);
                        }
                        Some(TaskStatusCase::Blocked(_)) => return Err(TaskError::ClaimBlocked),
                        Some(status) if task_status_case_terminal(status) => {
                            return Err(TaskError::ClaimFinished);
                        }
                        _ => (),
                    }
                }
                let reason = checked_reason(reason)?;
                let command = TaskCommand::Block {
                    epoch: proof.as_ref().map(|proof| proof.epoch),
                    reason: reason.clone(),
                };
                return Ok((command, vec![blocked_event(reason)]));
            }
            VercelTaskCommand::Unblock => {
                let command = TaskCommand::Unblock;
                let events = match status_case(self.status()) {
                    Some(TaskStatusCase::Blocked(_)) if self.needs().is_empty() => {
                        vec![unblocked_event()]
                    }
                    Some(TaskStatusCase::Blocked(_)) => self.decide(&command, actor, now_ms)?,
                    Some(status) if task_status_case_terminal(status) => {
                        return Err(TaskError::ClaimFinished);
                    }
                    _ => Vec::new(),
                };
                return Ok((command, events));
            }
            VercelTaskCommand::Assign { assignee } => {
                if task_status_terminal(self.status()) {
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
            VercelTaskCommand::SetNeeds { needs, completed } => {
                if task_status_terminal(self.status()) {
                    return Err(TaskError::ClaimFinished);
                }
                let expired = match status_case(self.status()) {
                    Some(TaskStatusCase::Claimed(claimed))
                        if claimed
                            .lease
                            .as_option()
                            .is_some_and(|lease| lease.expires_at_ms > now_ms) =>
                    {
                        return Err(TaskError::ClaimHeld);
                    }
                    Some(TaskStatusCase::Claimed(_)) => true,
                    _ => false,
                };
                if !completed.is_subset(needs) {
                    return Err(TaskError::InvalidDependencies);
                }
                let command = TaskCommand::SetNeeds {
                    needs: needs.clone(),
                    completed: completed.clone(),
                };
                if self.needs() == sorted_values(needs).as_slice() {
                    return Ok((command, Vec::new()));
                }
                let mut events = Vec::new();
                if expired {
                    events.push(expired_event());
                }
                events.push(needs_changed_event(needs.clone(), completed.clone()));
                if !needs.is_empty()
                    && needs == completed
                    && !matches!(status_case(self.status()), Some(TaskStatusCase::Blocked(_)))
                {
                    events.push(ready_event());
                }
                return Ok((command, events));
            }
            VercelTaskCommand::Cancel { reason } => {
                if matches!(
                    status_case(self.status()),
                    Some(TaskStatusCase::Completed(_) | TaskStatusCase::Canceled(_))
                ) {
                    return Err(TaskError::ClaimFinished);
                }
                if reason.trim().is_empty() {
                    return Err(TaskError::InvalidReason);
                }
                return Ok((TaskCommand::Cancel, vec![canceled_event()]));
            }
            VercelTaskCommand::Reopen => {
                let command = TaskCommand::Reopen;
                let events = match status_case(self.status()) {
                    Some(TaskStatusCase::Failed(_)) => self.decide(&command, actor, now_ms)?,
                    Some(TaskStatusCase::Canceled(_) | TaskStatusCase::Completed(_)) => {
                        return Err(TaskError::ClaimFinished);
                    }
                    _ => Vec::new(),
                };
                return Ok((command, events));
            }
            VercelTaskCommand::Claim {
                lease_ms, token_hash, ..
            } => {
                if self.vercel_claim(token_hash, now_ms).is_some() {
                    return Err(TaskError::ClaimHeld);
                }
                let mut events = match status_case(self.status()) {
                    Some(TaskStatusCase::Created(_)) => return Err(TaskError::ClaimWaiting),
                    Some(TaskStatusCase::Blocked(_)) => return Err(TaskError::ClaimBlocked),
                    Some(status) if task_status_case_terminal(status) => {
                        return Err(TaskError::ClaimFinished);
                    }
                    _ if self.assignee().is_some_and(|assignee| assignee != actor) => {
                        return Err(TaskError::ClaimAssigned);
                    }
                    Some(TaskStatusCase::Claimed(claimed))
                        if claimed
                            .lease
                            .as_option()
                            .is_some_and(|lease| lease.expires_at_ms > now_ms) =>
                    {
                        return Err(TaskError::ClaimHeld);
                    }
                    Some(TaskStatusCase::Claimed(claimed)) => {
                        let epoch = claimed.lease.as_option().map_or(0, |lease| lease.epoch);
                        self.decide(&TaskCommand::Expire { epoch }, actor, now_ms)?
                    }
                    _ => Vec::new(),
                };
                let mut ready = self.clone();
                for event in &events {
                    ready.apply(event);
                }
                if matches!(status_case(ready.status()), Some(TaskStatusCase::Created(_))) {
                    return Err(TaskError::ClaimWaiting);
                }
                let command = TaskCommand::Claim { lease_ms: *lease_ms };
                events.extend(ready.decide(&command, actor, now_ms)?);
                return Ok((command, events));
            }
            VercelTaskCommand::Renew {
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
            VercelTaskCommand::Release { epoch, token_hash } => (TaskCommand::Release { epoch: *epoch }, token_hash),
            VercelTaskCommand::Complete { epoch, token_hash, .. } => {
                (TaskCommand::Complete { epoch: *epoch }, token_hash)
            }
            VercelTaskCommand::Fail {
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

    fn apply_vercel_metadata(&mut self, action: &VercelTaskCommand, event: &TaskEvent) {
        match (action, event.event.as_ref()) {
            (VercelTaskCommand::Claim { token_hash, .. }, Some(TaskEventCase::Claimed(_))) => {
                self.claim_token_hash = Some(token_hash.0.to_vec());
            }
            (VercelTaskCommand::Complete { result, .. }, Some(TaskEventCase::Completed(_))) => {
                self.result.clone_from(result)
            }
            (VercelTaskCommand::Cancel { reason }, Some(TaskEventCase::Canceled(_))) => {
                self.cancel_reason = Some(reason.clone());
            }
            (VercelTaskCommand::Block { kind, .. }, Some(TaskEventCase::Blocked(_))) => {
                self.block_kind.clone_from(kind);
            }
            (VercelTaskCommand::Unblock, Some(TaskEventCase::Unblocked(_))) if self.needs().is_empty() => {
                self.status = ready_status().into();
            }
            (VercelTaskCommand::SetNeeds { .. }, Some(TaskEventCase::Expired(_))) => {
                self.status = ready_status().into();
            }
            (VercelTaskCommand::SetNeeds { .. }, Some(TaskEventCase::NeedsChanged(changed)))
                if !matches!(status_case(self.status()), Some(TaskStatusCase::Blocked(_))) =>
            {
                self.status = if changed.needs.as_option().is_none_or(|needs| needs.values.is_empty()) {
                    ready_status()
                } else {
                    created_status()
                }
                .into();
            }
            _ => {}
        }
    }

    fn block_kind(&self) -> Option<&str> {
        self.block_kind.as_deref()
    }

    fn hold_after_edit(&mut self) -> Option<TaskEvent> {
        if !matches!(
            status_case(self.status()),
            Some(TaskStatusCase::Created(_) | TaskStatusCase::Ready(_) | TaskStatusCase::Claimed(_))
        ) {
            return None;
        }
        let held = blocked_event("its text was edited by someone who does not own the task".into());
        self.apply(&held);
        self.block_kind = Some("edited".into());
        self.lease_is_workload = None;
        self.completion = Default::default();
        Some(held)
    }

    fn apply(&mut self, event: &TaskEvent) {
        match event.event.as_ref() {
            Some(TaskEventCase::Ready(_)) => self.status = ready_status().into(),
            Some(TaskEventCase::Claimed(claimed)) => {
                self.claim_token_hash = None;
                if let Some(lease) = claimed.lease.as_option() {
                    self.permission_request_ids.clear();
                    self.attempts = lease.epoch;
                    self.status = claimed_status(lease.clone()).into();
                }
            }
            Some(TaskEventCase::Renewed(renewed)) => {
                if let Some(TaskStatusCase::Claimed(claimed)) =
                    self.status.as_option_mut().and_then(|status| status.state.as_mut())
                    && let Some(lease) = claimed.lease.as_option_mut()
                {
                    lease.expires_at_ms = renewed.expires_at_ms;
                }
            }
            Some(TaskEventCase::Released(_))
            | Some(TaskEventCase::Expired(_))
            | Some(TaskEventCase::Unblocked(_))
            | Some(TaskEventCase::Reopened(_)) => {
                self.result = None;
                self.cancel_reason = None;
                self.permission = Default::default();
                self.live_run = Default::default();
                // Only a lost claim leaves a turn to resume. A worker
                // cancels its turn before it releases the claim, and the agent
                // keeps that cancel as the turn's end, so resuming the session
                // after a release would only replay the cancel; after a reopen
                // or unblock the old turn is settled too.
                if !matches!(event.event.as_ref(), Some(TaskEventCase::Expired(_))) {
                    self.session = None;
                }
                self.status = if matches!(
                    event.event.as_ref(),
                    Some(TaskEventCase::Released(_) | TaskEventCase::Expired(_))
                ) && self.claim_token_hash.is_some()
                {
                    ready_status()
                } else {
                    created_status()
                }
                .into();
            }
            Some(TaskEventCase::Completed(_)) => {
                self.permission = Default::default();
                self.live_run = Default::default();
                self.status = completed_status().into();
            }
            Some(TaskEventCase::Failed(failed)) => {
                self.permission = Default::default();
                self.live_run = Default::default();
                self.status = failed_status(failed.reason.clone()).into();
            }
            Some(TaskEventCase::Blocked(blocked)) => {
                self.block_kind = None;
                self.permission = Default::default();
                self.live_run = Default::default();
                self.status = blocked_status(blocked.reason.clone()).into();
            }
            Some(TaskEventCase::Canceled(_)) => {
                self.permission = Default::default();
                self.live_run = Default::default();
                self.status = canceled_status().into();
            }
            Some(TaskEventCase::SessionRecorded(recorded)) => {
                if self.session() != Some(recorded.session.as_str()) {
                    self.permission = Default::default();
                    self.live_run = Default::default();
                    self.session = Some(recorded.session.clone());
                }
            }
            Some(TaskEventCase::PermissionRequested(requested)) => {
                self.permission = requested.permission.clone();
                if let Some(id) = self.permission.as_option().and_then(|p| p.request_id.as_ref()) {
                    self.permission_request_ids.push(id.clone());
                }
            }
            Some(TaskEventCase::PermissionAnswered(answered)) => {
                if let Some(permission) = self.permission.as_option_mut()
                    && permission.request_id == answered.request_id
                    && permission.epoch == answered.epoch
                    && permission.session == answered.session
                    && permission.tool_call == answered.tool_call
                {
                    permission.response_option_id.clone_from(&answered.option_id);
                    permission.response_cancelled = answered.cancelled;
                }
            }
            Some(TaskEventCase::PermissionCleared(cleared)) => {
                if self
                    .permission()
                    .is_some_and(|pending| pending.request_id == cleared.request_id)
                {
                    self.permission = Default::default();
                }
            }
            Some(TaskEventCase::LiveRunRecorded(recorded)) => {
                self.live_run = recorded.live_run.clone();
            }
            Some(TaskEventCase::LiveRunCleared(_)) => self.live_run = Default::default(),
            Some(TaskEventCase::Assigned(assigned)) => {
                self.workload_only = false;
                self.assignee.clone_from(&assigned.assignee);
            }
            Some(TaskEventCase::DependencyChanged(change)) => {
                if self.needs().contains(&change.dependency)
                    && self
                        .observed_positions
                        .get(&change.dependency)
                        .is_none_or(|pos| *pos < change.observed_position)
                {
                    self.observed_positions
                        .insert(change.dependency.clone(), change.observed_position);
                    let mut completed: BTreeSet<_> = self.completed_needs().iter().cloned().collect();
                    if change.completed {
                        completed.insert(change.dependency.clone());
                    } else {
                        completed.remove(&change.dependency);
                    }
                    self.completed_needs = string_set(completed).into();
                    if !change.completed && matches!(status_case(self.status()), Some(TaskStatusCase::Ready(_))) {
                        self.status = created_status().into();
                    }
                }
            }
            Some(TaskEventCase::NeedsChanged(changed)) => {
                self.needs = changed.needs.clone();
                self.completed_needs = changed.completed.clone();
                if matches!(status_case(self.status()), Some(TaskStatusCase::Ready(_)))
                    && self.needs() != self.completed_needs()
                {
                    self.status = created_status().into();
                }
            }
            None => {}
        }
        if !matches!(status_case(self.status()), Some(TaskStatusCase::Claimed(_))) {
            self.claim_token_hash = None;
        }
        if !matches!(status_case(self.status()), Some(TaskStatusCase::Blocked(_))) {
            self.block_kind = None;
        }
    }

    fn decide_command(
        &self,
        command: &TaskCommand,
        actor: &str,
        now_ms: u64,
        token_hash: Option<&ClaimTokenHash>,
    ) -> Result<Vec<TaskEvent>, TaskError> {
        if actor.trim().is_empty() {
            return Err(TaskError::InvalidActor);
        }
        let event = match command {
            TaskCommand::Claim { lease_ms } if self.can_claim(actor) => claimed_event(Lease {
                holder: actor.to_owned(),
                epoch: self.attempts.checked_add(1).ok_or(TaskError::TooManyAttempts)?,
                expires_at_ms: lease_deadline(now_ms, *lease_ms)?,
            }),
            TaskCommand::Renew { epoch, lease_ms } => {
                let current = require_lease(self, actor, *epoch, now_ms, token_hash)?;
                let expires_at_ms = lease_deadline(now_ms, *lease_ms)?;
                if token_hash.is_none() && expires_at_ms <= current.expires_at_ms {
                    return Err(TaskError::InvalidDuration);
                }
                renewed_event(expires_at_ms)
            }
            TaskCommand::Release { epoch } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                released_event()
            }
            TaskCommand::Complete { epoch }
            | TaskCommand::CompleteWithReply { epoch, .. }
            | TaskCommand::FinishReview { epoch, .. } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                completed_event()
            }
            TaskCommand::Fail { epoch, reason: text } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                failed_event(checked_reason(text)?)
            }
            TaskCommand::RecordSession { epoch, session } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                // Recording the session again is recorded again, not
                // skipped: a write that decides no events fails as no change.
                session_recorded_event(checked_session(session)?.to_owned())
            }
            TaskCommand::RequestPermission {
                request_id,
                expires_at_ms,
                epoch,
                session,
                tool_call,
                options,
                operation,
            } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                let session = checked_session(session)?.to_owned();
                if self.session() != Some(&session) {
                    return Err(TaskError::PermissionMismatch);
                }
                if request_id.is_empty()
                    || request_id.len() > 128
                    || request_id.chars().any(|c| c.is_whitespace() || c.is_control())
                    || tool_call.trim().is_empty()
                    || options.is_empty()
                    || *expires_at_ms <= now_ms
                {
                    return Err(TaskError::InvalidPermission);
                }
                checked_permission_options(options)?;
                if let Some(pending) = self.permission()
                    && pending.expires_at_ms.is_some_and(|expiry| expiry > now_ms)
                {
                    return if pending.request_id.as_ref() == Some(request_id)
                        && pending.expires_at_ms == Some(*expires_at_ms)
                        && pending.epoch == *epoch
                        && pending.session == session
                        && pending.tool_call == *tool_call
                        && pending.options == *options
                        && pending.operation == *operation
                    {
                        Ok(vec![])
                    } else {
                        Err(TaskError::PermissionPending)
                    };
                }
                if self.permission_request_ids.contains(request_id) {
                    return Err(TaskError::PermissionMismatch);
                }
                permission_requested_event(v1::TaskPermission {
                    request_id: Some(request_id.clone()),
                    expires_at_ms: Some(*expires_at_ms),
                    epoch: *epoch,
                    session,
                    tool_call: tool_call.clone(),
                    options: options.clone(),
                    operation: operation.clone(),
                    response_option_id: Some(String::new()),
                    response_cancelled: Some(false),
                })
            }
            TaskCommand::AnswerPermission {
                request_id,
                epoch,
                session,
                tool_call,
                option_id,
                cancelled,
            } => {
                require_permission_lease(self, *epoch, now_ms)?;
                let pending = self.permission().ok_or(TaskError::PermissionMismatch)?;
                if pending.request_id.as_ref() != Some(request_id)
                    || pending.epoch != *epoch
                    || pending.session != *session
                    || pending.tool_call != *tool_call
                {
                    return Err(TaskError::PermissionMismatch);
                }
                if pending.expires_at_ms.is_none_or(|deadline| now_ms >= deadline) {
                    return Err(TaskError::PermissionMismatch);
                }
                if (*cancelled && !option_id.is_empty())
                    || (!*cancelled && !pending.options.iter().any(|option| option.option_id == *option_id))
                {
                    return Err(TaskError::PermissionOption);
                }
                if !pending.response_option_id.as_deref().unwrap_or_default().is_empty()
                    || pending.response_cancelled.unwrap_or(false)
                {
                    return Err(TaskError::PermissionPending);
                }
                permission_answered_event(request_id, *epoch, session, tool_call, option_id, *cancelled)
            }
            TaskCommand::ClearPermission {
                request_id,
                epoch,
                session,
                tool_call,
            } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                let pending = self.permission().ok_or(TaskError::PermissionMismatch)?;
                if pending.request_id.as_ref() != Some(request_id)
                    || pending.epoch != *epoch
                    || pending.session != *session
                    || pending.tool_call != *tool_call
                {
                    return Err(TaskError::PermissionMismatch);
                }
                permission_cleared_event(request_id)
            }
            TaskCommand::RecordLiveRun {
                epoch,
                session,
                live_run,
            } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                checked_session(session)?;
                if self.session() != Some(session) {
                    return Err(TaskError::PermissionMismatch);
                }
                if live_run
                    .checkout
                    .as_deref()
                    .is_some_and(|value| value.trim().is_empty())
                    || !live_run.agent.as_deref().is_some_and(|value| !value.trim().is_empty())
                    || !live_run
                        .liveness
                        .as_deref()
                        .is_some_and(|value| !value.trim().is_empty())
                {
                    return Err(TaskError::InvalidPermission);
                }
                // Even an unchanged snapshot needs a durable receipt. A delayed
                // copy must not overwrite an intervening record or clear.
                live_run_recorded_event(live_run.clone())
            }
            TaskCommand::ClearLiveRun { epoch, session } => {
                require_lease(self, actor, *epoch, now_ms, token_hash)?;
                checked_session(session)?;
                if self.session() != Some(session) {
                    return Err(TaskError::PermissionMismatch);
                }
                // Bind the key even if the projection is already empty.
                live_run_cleared_event()
            }
            TaskCommand::Block { epoch, reason: text }
                if matches!(
                    status_case(self.status()),
                    Some(TaskStatusCase::Ready(_) | TaskStatusCase::Created(_) | TaskStatusCase::Claimed(_))
                ) =>
            {
                match epoch {
                    Some(epoch) => {
                        require_lease(self, actor, *epoch, now_ms, token_hash)?;
                    }
                    None if matches!(status_case(self.status()), Some(TaskStatusCase::Claimed(_))) => {
                        return Err(TaskError::StaleLease);
                    }
                    None => {}
                }
                blocked_event(checked_reason(text)?)
            }
            TaskCommand::Unblock if matches!(status_case(self.status()), Some(TaskStatusCase::Blocked(_))) => {
                unblocked_event()
            }
            TaskCommand::Cancel if !task_status_terminal(self.status()) => canceled_event(),
            TaskCommand::Reopen if task_status_terminal(self.status()) => reopened_event(),
            TaskCommand::Assign { assignee } => {
                if assignee.as_deref().is_some_and(|name| name.trim().is_empty()) {
                    return Err(TaskError::InvalidActor);
                }
                if self.assignee == *assignee {
                    return Ok(vec![]);
                }
                assigned_event(assignee.clone())
            }
            TaskCommand::SetNeeds { needs, completed } if self.can_edit_needs() => {
                if !completed.is_subset(needs) {
                    return Err(TaskError::InvalidDependencies);
                }
                if self.needs() == sorted_values(needs).as_slice()
                    && self.completed_needs() == sorted_values(completed).as_slice()
                {
                    return Ok(vec![]);
                }
                needs_changed_event(needs.clone(), completed.clone())
            }
            TaskCommand::DependencyChanged {
                dependency,
                completed,
                observed_position,
            } if *observed_position != 0 => {
                if !self.needs().contains(dependency)
                    || self.status().is_completed()
                    || self
                        .observed_positions
                        .get(dependency)
                        .is_some_and(|pos| pos >= observed_position)
                {
                    return Ok(vec![]);
                }
                task_event(TaskEventCase::DependencyChanged(Box::new(
                    v1::TaskDependencyChangedEvent {
                        dependency: dependency.clone(),
                        completed: *completed,
                        observed_position: *observed_position,
                        position_only: Some(self.completed_needs().contains(dependency) == *completed),
                    },
                )))
            }
            TaskCommand::DependencyChanged {
                dependency, completed, ..
            } => {
                if !self.needs().iter().any(|need| need == dependency)
                    || self.completed_needs().iter().any(|need| need == dependency) == *completed
                {
                    return Ok(vec![]);
                }
                let mut satisfied: BTreeSet<String> = self.completed_needs().iter().cloned().collect();
                if *completed {
                    satisfied.insert(dependency.clone());
                } else {
                    satisfied.remove(dependency);
                }
                needs_changed_event(self.needs().iter().cloned().collect(), satisfied)
            }
            TaskCommand::Expire { epoch } => match status_case(self.status()) {
                Some(TaskStatusCase::Claimed(claimed))
                    if claimed
                        .lease
                        .as_option()
                        .is_some_and(|lease| lease.epoch == *epoch && lease.expires_at_ms <= now_ms) =>
                {
                    expired_event()
                }
                _ => return Ok(vec![]),
            },
            _ => return Err(TaskError::InvalidState),
        };
        let mut projected = self.clone();
        projected.apply(&event);
        let ready = matches!(status_case(projected.status()), Some(TaskStatusCase::Created(_)))
            && projected.needs() == projected.completed_needs();
        let mut events = vec![event];
        if ready {
            events.push(ready_event());
        }
        Ok(events)
    }
}

fn status_case(status: &TaskStatus) -> Option<&TaskStatusCase> {
    status.state.as_ref()
}

fn task_status_as_str(status: &TaskStatus) -> &'static str {
    match status_case(status) {
        Some(TaskStatusCase::Created(_)) => "created",
        Some(TaskStatusCase::Ready(_)) => "ready",
        Some(TaskStatusCase::Claimed(_)) => "claimed",
        Some(TaskStatusCase::Blocked(_)) => "blocked",
        Some(TaskStatusCase::Completed(_)) => "completed",
        Some(TaskStatusCase::Failed(_)) => "failed",
        Some(TaskStatusCase::Canceled(_)) => "canceled",
        None => "",
    }
}

fn task_status_terminal(status: &TaskStatus) -> bool {
    matches!(
        status_case(status),
        Some(TaskStatusCase::Completed(_) | TaskStatusCase::Failed(_) | TaskStatusCase::Canceled(_))
    )
}

fn task_status_case_terminal(status: &TaskStatusCase) -> bool {
    matches!(
        status,
        TaskStatusCase::Completed(_) | TaskStatusCase::Failed(_) | TaskStatusCase::Canceled(_)
    )
}

fn string_set(values: BTreeSet<String>) -> v1::StringSet {
    v1::StringSet {
        values: values.into_iter().collect(),
    }
}

fn sorted_values(values: &BTreeSet<String>) -> Vec<String> {
    values.iter().cloned().collect()
}

fn created_status() -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Created(Box::default())),
    }
}

fn ready_status() -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Ready(Box::default())),
    }
}

fn claimed_status(lease: Lease) -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Claimed(Box::new(v1::TaskStatusClaimed {
            lease: lease.into(),
        }))),
    }
}

fn blocked_status(reason: String) -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Blocked(Box::new(v1::TaskStatusBlocked { reason }))),
    }
}

fn completed_status() -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Completed(Box::default())),
    }
}

fn failed_status(reason: String) -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Failed(Box::new(v1::TaskStatusFailed { reason }))),
    }
}

fn canceled_status() -> TaskStatus {
    TaskStatus {
        state: Some(TaskStatusCase::Canceled(Box::default())),
    }
}

fn task_event(event: TaskEventCase) -> TaskEvent {
    TaskEvent { event: Some(event) }
}

fn ready_event() -> TaskEvent {
    task_event(TaskEventCase::Ready(Box::default()))
}

fn claimed_event(lease: Lease) -> TaskEvent {
    task_event(TaskEventCase::Claimed(Box::new(v1::TaskClaimedEvent {
        lease: lease.into(),
    })))
}

fn renewed_event(expires_at_ms: u64) -> TaskEvent {
    task_event(TaskEventCase::Renewed(Box::new(v1::TaskRenewedEvent { expires_at_ms })))
}

fn released_event() -> TaskEvent {
    task_event(TaskEventCase::Released(Box::default()))
}

fn completed_event() -> TaskEvent {
    task_event(TaskEventCase::Completed(Box::default()))
}

fn failed_event(reason: String) -> TaskEvent {
    task_event(TaskEventCase::Failed(Box::new(v1::TaskFailedEvent { reason })))
}

fn blocked_event(reason: String) -> TaskEvent {
    task_event(TaskEventCase::Blocked(Box::new(v1::TaskBlockedEvent { reason })))
}

fn unblocked_event() -> TaskEvent {
    task_event(TaskEventCase::Unblocked(Box::default()))
}

fn canceled_event() -> TaskEvent {
    task_event(TaskEventCase::Canceled(Box::default()))
}

fn reopened_event() -> TaskEvent {
    task_event(TaskEventCase::Reopened(Box::default()))
}

fn assigned_event(assignee: Option<String>) -> TaskEvent {
    task_event(TaskEventCase::Assigned(Box::new(v1::TaskAssignedEvent { assignee })))
}

fn needs_changed_event(needs: BTreeSet<String>, completed: BTreeSet<String>) -> TaskEvent {
    task_event(TaskEventCase::NeedsChanged(Box::new(v1::TaskNeedsChangedEvent {
        needs: string_set(needs).into(),
        completed: string_set(completed).into(),
    })))
}

fn session_recorded_event(session: String) -> TaskEvent {
    task_event(TaskEventCase::SessionRecorded(Box::new(v1::TaskSessionRecordedEvent {
        session,
    })))
}

fn permission_requested_event(permission: v1::TaskPermission) -> TaskEvent {
    task_event(TaskEventCase::PermissionRequested(Box::new(
        v1::TaskPermissionRequestedEvent {
            permission: permission.into(),
        },
    )))
}

fn permission_answered_event(
    request_id: &str,
    epoch: u64,
    session: &str,
    tool_call: &str,
    option_id: &str,
    cancelled: bool,
) -> TaskEvent {
    task_event(TaskEventCase::PermissionAnswered(Box::new(
        v1::TaskPermissionAnsweredEvent {
            request_id: Some(request_id.to_owned()),
            epoch,
            session: session.to_owned(),
            tool_call: tool_call.to_owned(),
            option_id: Some(option_id.to_owned()),
            cancelled: Some(cancelled),
        },
    )))
}

fn permission_cleared_event(request_id: &str) -> TaskEvent {
    task_event(TaskEventCase::PermissionCleared(Box::new(
        v1::TaskPermissionClearedEvent {
            request_id: Some(request_id.to_owned()),
        },
    )))
}

fn live_run_recorded_event(live_run: v1::TaskLiveRun) -> TaskEvent {
    task_event(TaskEventCase::LiveRunRecorded(Box::new(v1::TaskLiveRunRecordedEvent {
        live_run: live_run.into(),
    })))
}

fn live_run_cleared_event() -> TaskEvent {
    task_event(TaskEventCase::LiveRunCleared(Box::default()))
}

fn expired_event() -> TaskEvent {
    task_event(TaskEventCase::Expired(Box::default()))
}

fn require_lease<'a>(
    task: &'a Task,
    actor: &str,
    epoch: u64,
    now_ms: u64,
    token_hash: Option<&ClaimTokenHash>,
) -> Result<&'a Lease, TaskError> {
    if let Some(token_hash) = token_hash {
        return task
            .vercel_claim(token_hash, now_ms)
            .filter(|lease| lease.epoch == epoch)
            .ok_or(TaskError::StaleLease);
    }
    match status_case(task.status()) {
        Some(TaskStatusCase::Claimed(claimed))
            if task.claim_token_hash.is_none()
                && claimed
                    .lease
                    .as_option()
                    .is_some_and(|lease| lease.held_by(actor, epoch, now_ms)) =>
        {
            claimed.lease.as_option().ok_or(TaskError::StaleLease)
        }
        _ => Err(TaskError::StaleLease),
    }
}

fn checked_reason(text: &str) -> Result<String, TaskError> {
    if text.trim().is_empty() {
        return Err(TaskError::InvalidReason);
    }
    Ok(text.to_owned())
}

fn checked_session(session: &str) -> Result<&str, TaskError> {
    if session.is_empty()
        || session.len() > crate::constants::MAX_SESSION_BYTES
        || session.chars().any(char::is_control)
    {
        return Err(TaskError::InvalidSession);
    }
    Ok(session)
}

fn checked_permission_options(options: &[v1::TaskPermissionOption]) -> Result<(), TaskError> {
    if options
        .iter()
        .any(|option| option.option_id.trim().is_empty() || option.label.trim().is_empty())
    {
        return Err(TaskError::InvalidPermission);
    }
    let mut ids = BTreeSet::new();
    if options.iter().any(|option| !ids.insert(option.option_id.as_str())) {
        return Err(TaskError::InvalidPermission);
    }
    Ok(())
}

fn require_permission_lease(task: &Task, epoch: u64, now_ms: u64) -> Result<(), TaskError> {
    match task.status().case() {
        Some(TaskStatusCase::Claimed(claimed))
            if claimed
                .lease
                .as_option()
                .is_some_and(|lease| lease.epoch == epoch && lease.expires_at_ms > now_ms) =>
        {
            Ok(())
        }
        _ => Err(TaskError::StaleLease),
    }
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
        if !matches!(status_case(candidate.task.status()), Some(TaskStatusCase::Ready(_)))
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
mod tests;
