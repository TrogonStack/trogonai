use super::*;
use crate::access::{AccessError, Caller};
use crate::issue_relationships::OneBoard;
use board_domain::triage::{TriageDecision, TriageEntry, TriageError, TriageState};
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::issues::{IssueBookEventCase, v1};

use super::proto::IssueCodecError;

#[cfg(feature = "test-support")]
pub mod test_hook;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Intake {
    pub(crate) entry_id: String,
    pub(crate) form_id: String,
    pub(crate) form_revision: u64,
    pub(crate) submission_id: String,
    pub(crate) rule_id: Option<String>,
    pub(crate) requested_reviewer: Option<String>,
    pub(crate) reviewer: Option<String>,
}

impl Intake {
    pub(crate) fn entry(&self, issue_id: &str, now: u64) -> TriageEntry {
        TriageEntry {
            id: self.entry_id.clone(),
            issue_id: issue_id.to_owned(),
            revision: 1,
            form_id: self.form_id.clone(),
            form_revision: self.form_revision,
            submission_id: self.submission_id.clone(),
            rule_id: self.rule_id.clone(),
            requested_reviewer: self.requested_reviewer.clone(),
            reviewer: self.reviewer.clone(),
            state: TriageState::Pending,
            snoozed_until_ms: None,
            created_at_ms: now,
            updated_at_ms: now,
            decision: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReviewRequest {
    pub board: String,
    pub issue_id: String,
    pub recipient: String,
    pub triage_entry_id: String,
    pub revision: u64,
    pub requested_by: String,
    pub preview: String,
}

#[derive(Clone, Debug)]
pub struct FormSubmission {
    pub issue: Issue,
    pub triage_entry: Option<TriageEntry>,
}

#[derive(Clone, Debug)]
pub struct TriageDecisionResult {
    pub entry: TriageEntry,
    pub decision: TriageDecision,
    pub applied: bool,
}

#[derive(Clone, Debug)]
pub struct AcceptTriage {
    pub entry_id: String,
    pub expected: u64,
    pub classification: String,
    pub assignee: String,
    pub key: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DuplicateTriage {
    pub entry_id: String,
    pub expected: u64,
    pub target: String,
    pub key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriageView {
    Active,
    Unassigned,
    Snoozed,
    All,
}

impl TriageView {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "" | "active" => Some(Self::Active),
            "unassigned" => Some(Self::Unassigned),
            "snoozed" => Some(Self::Snoozed),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

fn state_from_str(value: &str) -> Result<TriageState, IssueCodecError> {
    match value {
        "pending" => Ok(TriageState::Pending),
        "snoozed" => Ok(TriageState::Snoozed),
        "accepted" => Ok(TriageState::Accepted),
        "declined" => Ok(TriageState::Declined),
        "duplicate" => Ok(TriageState::Duplicate),
        _ => Err(IssueCodecError::Invalid("triage state")),
    }
}

fn decision_to_proto(value: &TriageDecision) -> v1::TriageDecision {
    v1::TriageDecision {
        outcome: value.outcome.as_str().to_owned(),
        classification: value.classification.clone(),
        assignee: value.assignee.clone(),
        reason: value.reason.clone(),
        duplicate_of: value.duplicate_of.clone(),
        decided_by: value.decided_by.clone(),
        decided_at_ms: value.decided_at_ms,
        issue_revision: value.issue_revision,
        idempotency_key: value.idempotency_key.clone(),
    }
}

fn decision_from_proto(value: &v1::TriageDecision) -> Result<TriageDecision, IssueCodecError> {
    Ok(TriageDecision {
        outcome: state_from_str(&value.outcome)?,
        classification: value.classification.clone(),
        assignee: value.assignee.clone(),
        reason: value.reason.clone(),
        duplicate_of: value.duplicate_of.clone(),
        decided_by: value.decided_by.clone(),
        decided_at_ms: value.decided_at_ms,
        issue_revision: value.issue_revision,
        idempotency_key: value.idempotency_key.clone(),
    })
}

pub(super) fn entry_to_proto(value: &TriageEntry) -> v1::TriageEntry {
    v1::TriageEntry {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        revision: value.revision,
        form_id: value.form_id.clone(),
        form_revision: value.form_revision,
        submission_id: (!value.submission_id.is_empty()).then(|| value.submission_id.clone()),
        rule_id: value.rule_id.clone(),
        requested_reviewer: value.requested_reviewer.clone(),
        reviewer: value.reviewer.clone(),
        state: value.state.as_str().to_owned(),
        snoozed_until_ms: value.snoozed_until_ms,
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        decision: value.decision.as_ref().map(decision_to_proto).into(),
    }
}

pub(super) fn entry_from_proto(value: &v1::TriageEntry) -> Result<TriageEntry, IssueCodecError> {
    if value.id.is_empty() || value.issue_id.is_empty() || value.form_id.is_empty() {
        return Err(IssueCodecError::Invalid("triage entry"));
    }
    Ok(TriageEntry {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        revision: value.revision,
        form_id: value.form_id.clone(),
        form_revision: value.form_revision,
        submission_id: value.submission_id.clone().unwrap_or_default(),
        rule_id: value.rule_id.clone(),
        requested_reviewer: value.requested_reviewer.clone(),
        reviewer: value.reviewer.clone(),
        state: state_from_str(&value.state)?,
        snoozed_until_ms: value.snoozed_until_ms,
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        decision: value.decision.as_option().map(decision_from_proto).transpose()?,
    })
}

pub(super) fn apply_entry(book: &mut Book, entry: TriageEntry) -> Result<(), IssueError> {
    if !book.issues.contains_key(&entry.issue_id) {
        return Err(IssueError::Invalid("triage issue"));
    }
    if let Some(existing) = book.triage.get(&entry.id) {
        if existing.issue_id != entry.issue_id
            || existing.decision.is_some()
            || entry.revision != existing.revision.saturating_add(1)
        {
            return Err(IssueError::Invalid("triage transition"));
        }
    } else {
        if entry.revision != 1 || book.triage.values().any(|existing| existing.issue_id == entry.issue_id) {
            return Err(IssueError::Invalid("triage intake"));
        }
    }
    book.triage.insert(entry.id.clone(), entry);
    Ok(())
}

fn kind_for(prior: &Issue, next: &Issue) -> Kind {
    match (prior.is_open(), next.is_open()) {
        (true, false) => Kind::Closed,
        (false, true) => Kind::Reopened,
        _ if std::mem::discriminant(&next.data.status) != std::mem::discriminant(&prior.data.status) => {
            Kind::StatusChanged
        }
        _ => Kind::Updated,
    }
}

#[derive(Clone)]
enum TriageAction {
    Take,
    Wake,
    Reassign {
        reviewer: String,
    },
    Snooze {
        until_ms: u64,
    },
    Decline {
        reason: String,
        key: Option<String>,
    },
    Accept {
        classification: String,
        assignee: String,
        key: Option<String>,
    },
    Duplicate {
        target: String,
        key: Option<String>,
    },
}

#[derive(Clone)]
struct TriageCommand {
    entry_id: String,
    expected: u64,
    action: TriageAction,
    board: Board,
    caller: Caller,
    verified_reviewer: Option<String>,
    verified_assignee: Option<Principal>,
    validated_canonical: Option<String>,
    now: u64,
}

impl TriageCommand {
    fn advance(entry: &mut TriageEntry, now: u64) -> Result<(), TriageError> {
        entry.revision = entry
            .revision
            .checked_add(1)
            .ok_or(TriageError::Invalid("triage revision"))?;
        entry.updated_at_ms = now;
        Ok(())
    }

    fn decision(outcome: TriageState, actor: String, now: u64, key: Option<String>) -> TriageDecision {
        TriageDecision {
            outcome,
            classification: None,
            assignee: None,
            reason: None,
            duplicate_of: None,
            decided_by: actor,
            decided_at_ms: now,
            issue_revision: None,
            idempotency_key: key,
        }
    }

    fn queue_event(entry: TriageEntry) -> LedgerEvent {
        LedgerEvent {
            event: Some(IssueBookEventCase::TriageChanged(Box::new(v1::TriageChanged {
                entry: entry_to_proto(&entry).into(),
            }))),
        }
    }

    fn issue_event(
        &self,
        book: &Book,
        prior: &Issue,
        mut next: Issue,
        entry: TriageEntry,
    ) -> Result<LedgerEvent, TriageError> {
        let base = board_domain::workflow_step::WorkflowBaseStatus::from_issue_status(&next.data.status);
        next.workflow_step_id = Some(
            book.workflow
                .resolve_status(base, prior.workflow_step_id.as_ref())
                .map_err(|_| IssueError::Invalid("workflow step"))?,
        );
        let canonical = |issue: &Issue| match &issue.data.status {
            IssueStatus::Duplicate { canonical } => Some(canonical.clone()),
            _ => None,
        };
        let previous = canonical(prior);
        let current = canonical(&next);
        let event = IssueEvent {
            status_change: board_domain::issue_status::StatusChange::capture_with_steps(
                Some(prior),
                &next,
                book.issue_step_descriptor(prior),
                book.issue_step_descriptor(&next),
            ),
            work: None,
            approval: None,
            duplicate_change: (previous != current).then_some(DuplicateChange { previous, current }),
            triage: Some(entry),
            uploads: Vec::new(),
            kind: kind_for(prior, &next),
            issue: next,
            actor: self.caller.actor(),
            receipt: None,
        };
        event
            .ledger_event()
            .map_err(|_| TriageError::Invalid("triage event codec"))
    }
}

impl Decider for TriageCommand {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = TriageError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        STREAM
    }

    fn decide(book: &Book, cmd: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = book.triage.get(&cmd.entry_id).cloned().ok_or(TriageError::Missing)?;
        if current.revision != cmd.expected {
            return Err(TriageError::RevisionConflict);
        }
        if matches!(cmd.action, TriageAction::Wake) {
            if current.state != TriageState::Snoozed || current.snoozed_until_ms.is_none_or(|until| until > cmd.now) {
                return Err(TriageError::Invalid("triage wake"));
            }
            let mut entry = current;
            entry.state = TriageState::Pending;
            entry.snoozed_until_ms = None;
            Self::advance(&mut entry, cmd.now)?;
            return Ok(Decision::event(Self::queue_event(entry)));
        }
        if current.decision.is_some() {
            return Err(TriageError::AlreadyDecided);
        }
        let issue = book
            .issues
            .get(&current.issue_id)
            .cloned()
            .ok_or(TriageError::Missing)?;
        let rights = cmd.board.resolve(&cmd.caller.access, &issue.data.channel).permissions;
        if !rights.contains(&Permission::Read) {
            return Err(TriageError::Missing);
        }
        let manager = rights.contains(&Permission::Manage);
        if !manager && !rights.contains(&Permission::Label) {
            return Err(TriageError::Denied);
        }
        let actor = cmd.caller.actor();
        let reviewer = current.reviewer.as_deref() == Some(actor.as_str());
        let mut entry = current.clone();
        let event = match &cmd.action {
            TriageAction::Take => {
                entry.reviewer = Some(actor);
                entry.state = TriageState::Pending;
                entry.snoozed_until_ms = None;
                Self::advance(&mut entry, cmd.now)?;
                Self::queue_event(entry)
            }
            TriageAction::Wake => return Err(TriageError::Invalid("triage wake")),
            TriageAction::Reassign { reviewer: target } => {
                if target.trim().is_empty() || target.len() > 256 || cmd.verified_reviewer.is_none() {
                    return Err(TriageError::Invalid("triage reviewer"));
                }
                entry.reviewer = cmd.verified_reviewer.clone();
                Self::advance(&mut entry, cmd.now)?;
                Self::queue_event(entry)
            }
            TriageAction::Snooze { until_ms } => {
                if *until_ms <= cmd.now {
                    return Err(TriageError::Invalid("triage snooze"));
                }
                entry.state = TriageState::Snoozed;
                entry.snoozed_until_ms = Some(*until_ms);
                Self::advance(&mut entry, cmd.now)?;
                Self::queue_event(entry)
            }
            TriageAction::Decline { reason, key } => {
                if !reviewer && !manager {
                    return Err(TriageError::Denied);
                }
                if reason.trim().is_empty() || reason.len() > 4096 {
                    return Err(TriageError::Invalid("triage reason"));
                }
                entry.state = TriageState::Declined;
                entry.decision = Some(TriageDecision {
                    reason: Some(reason.clone()),
                    ..Self::decision(TriageState::Declined, actor, cmd.now, key.clone())
                });
                Self::advance(&mut entry, cmd.now)?;
                Self::queue_event(entry)
            }
            TriageAction::Accept {
                classification,
                assignee,
                key,
            } => {
                if !reviewer && !manager {
                    return Err(TriageError::Denied);
                }
                if classification.trim().is_empty() || classification.len() > 256 {
                    return Err(TriageError::Invalid("triage classification"));
                }
                if assignee.trim().is_empty() || assignee.len() > 256 {
                    return Err(TriageError::Invalid("triage assignee"));
                }
                if !issue.is_open() {
                    return Err(TriageError::Invalid("triage issue"));
                }
                let principal = cmd
                    .verified_assignee
                    .clone()
                    .ok_or(TriageError::Invalid("triage assignee"))?;
                let principal_id = match &principal {
                    Principal::Person(id) | Principal::Workload(id) => id.as_str(),
                };
                if principal_id != assignee {
                    return Err(TriageError::Invalid("triage assignee"));
                }
                let workloads = match principal {
                    Principal::Workload(id) => [id.as_str().to_owned()].into(),
                    Principal::Person(_) => BTreeSet::new(),
                };
                let changes = vec![
                    IssueChange::IssueType(Some(classification.clone())),
                    IssueChange::VerifiedAssignees {
                        ids: [assignee.clone()].into(),
                        workloads,
                    },
                ];
                let next = issue.apply(&changes, cmd.now)?;
                book.catalog.validate_issue(&next.data, Some(&issue.data))?;
                entry.state = TriageState::Accepted;
                entry.decision = Some(TriageDecision {
                    classification: Some(classification.clone()),
                    assignee: Some(assignee.clone()),
                    issue_revision: Some(next.revision),
                    ..Self::decision(TriageState::Accepted, actor, cmd.now, key.clone())
                });
                Self::advance(&mut entry, cmd.now)?;
                return Ok(Decision::event(cmd.issue_event(book, &issue, next, entry)?));
            }
            TriageAction::Duplicate { target, key } => {
                if !reviewer && !manager {
                    return Err(TriageError::Denied);
                }
                let canonical = cmd
                    .validated_canonical
                    .clone()
                    .ok_or(TriageError::Invalid("duplicate target"))?;
                if canonical == issue.id
                    || book
                        .get(&canonical)
                        .is_ok_and(|target_issue| target_issue.id == issue.id)
                {
                    return Err(TriageError::Invalid("duplicate target"));
                }
                if target.trim().is_empty() || target.len() > 256 {
                    return Err(TriageError::Invalid("duplicate target"));
                }
                let next = issue.apply(
                    &[IssueChange::Status(IssueStatus::Duplicate {
                        canonical: canonical.clone(),
                    })],
                    cmd.now,
                )?;
                book.catalog.validate_issue(&next.data, Some(&issue.data))?;
                entry.state = TriageState::Duplicate;
                entry.decision = Some(TriageDecision {
                    duplicate_of: Some(canonical),
                    issue_revision: Some(next.revision),
                    ..Self::decision(TriageState::Duplicate, actor, cmd.now, key.clone())
                });
                Self::advance(&mut entry, cmd.now)?;
                return Ok(Decision::event(cmd.issue_event(book, &issue, next, entry)?));
            }
        };
        Ok(Decision::event(event))
    }
}

struct AppliedTriage {
    entry: TriageEntry,
    applied: bool,
}

struct TriageAttempt {
    issue: Issue,
    command: TriageCommand,
}

async fn keep_triage_attempt(attempt: TriageAttempt, _family: u64) -> Result<TriageCommand> {
    Ok(attempt.command)
}

impl Store {
    async fn triage_entry_by_id(&self, board: &str, id: &str) -> Result<TriageEntry> {
        let book = self.issue_book(board).await?;
        book.triage.get(id).cloned().ok_or_else(|| TriageError::Missing.into())
    }

    async fn execute_triage<F, Fut>(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        entry_id: &str,
        expected: u64,
        mut command: TriageCommand,
        prepare: F,
    ) -> Result<AppliedTriage>
    where
        F: Fn(TriageAttempt, u64) -> Fut + Sync,
        Fut: std::future::Future<Output = Result<TriageCommand>> + Send,
    {
        for _ in 0..10 {
            let duplicate = matches!(command.action, TriageAction::Duplicate { .. });
            let family = if duplicate { self.issue_ledgers_last().await? } else { 0 };
            let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            let grants = self.board_state(board).await?;
            let (book, at) = self.issue_book_at(board).await?;
            let current = book.triage.get(entry_id).cloned().ok_or(TriageError::Missing)?;
            if current.decision.is_some() {
                return Ok(AppliedTriage {
                    entry: current,
                    applied: false,
                });
            }
            if current.revision != expected {
                return Err(TriageError::RevisionConflict.into());
            }
            let issue = book.get(&current.issue_id)?.clone();
            if !matches!(command.action, TriageAction::Wake) {
                let rights = grants.resolve(&caller.access, &issue.data.channel).permissions;
                if !rights.contains(&Permission::Read) {
                    return Err(TriageError::Missing.into());
                }
                if !rights.contains(&Permission::Label) && !rights.contains(&Permission::Manage) {
                    return Err(TriageError::Denied.into());
                }
                if self.thread_state(board, &issue.id).await?.conversation.locked
                    && !rights.contains(&Permission::Manage)
                {
                    return Err(AccessError::Denied.into());
                }
            }
            command.board = grants;
            command.caller = caller;
            command = prepare(TriageAttempt { issue, command }, family).await?;
            let actor = command.caller.actor();
            #[cfg(feature = "test-support")]
            test_hook::checkpoint().await;
            let committed = if duplicate {
                self.commit_in_family(board, &command, &actor, family).await
            } else {
                self.commit_at(board, &command, &actor, at).await
            };
            match committed {
                Ok(true) => {
                    return Ok(AppliedTriage {
                        entry: self.triage_entry_by_id(board, entry_id).await?,
                        applied: true,
                    });
                }
                Ok(false) => {}
                Err(error)
                    if error.chain().any(|cause| {
                        matches!(cause.downcast_ref::<TriageError>(), Some(TriageError::RevisionConflict))
                    }) => {}
                Err(error) => return Err(error),
            }
        }
        Err(TriageError::RevisionConflict.into())
    }

    async fn wake_due_triage(&self, board: &str) -> Result<()> {
        let now = crate::clock::clock_ms()?;
        // Waking a due entry is a system transition, not an action by the
        // reader that happened to observe the deadline.
        let system = Caller {
            credential_until: None,
            access: AccessContext {
                github: None,
                principal: Principal::Person("triage-wake".to_owned().try_into()?),
                groups: BTreeSet::new(),
                role_cap: BTreeSet::new(),
                delegated_cap: None,
            },
            can_create_board: false,
            profile: None,
            profile_details: None,
        };
        for _ in 0..16 {
            let due = {
                let book = self.issue_book(board).await?;
                book.triage
                    .values()
                    .find(|entry| {
                        entry.state == TriageState::Snoozed
                            && entry.snoozed_until_ms.is_some_and(|until| until <= now)
                            && book.get(&entry.issue_id).is_ok()
                    })
                    .map(|entry| (entry.id.clone(), entry.revision))
            };
            let Some((id, revision)) = due else {
                return Ok(());
            };
            let command = TriageCommand {
                entry_id: id.clone(),
                expected: revision,
                action: TriageAction::Wake,
                board: self.board_state(board).await?,
                caller: system.clone(),
                verified_reviewer: None,
                verified_assignee: None,
                validated_canonical: None,
                now,
            };
            let callers = OneBoard { board, caller: &system };
            match self
                .execute_triage(board, &callers, &id, revision, command, keep_triage_attempt)
                .await
            {
                Ok(_) => {}
                Err(error)
                    if error.chain().any(|cause| {
                        matches!(
                            cause.downcast_ref::<TriageError>(),
                            Some(TriageError::RevisionConflict | TriageError::Missing)
                        ) || matches!(
                            cause.downcast_ref::<IssueError>(),
                            Some(IssueError::Missing | IssueError::TransferLocked { .. })
                        )
                    }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn authorize_queue(&self, board: &Board, caller: &Caller, channel: &ChannelPath) -> Result<()> {
        let rights = board.resolve(&caller.access, channel).permissions;
        ensure!(rights.contains(&Permission::Read), IssueError::Missing);
        ensure!(
            rights.contains(&Permission::Label) || rights.contains(&Permission::Manage),
            AccessError::Denied
        );
        Ok(())
    }

    fn triage_entry_channel<'a>(book: &'a Book, entry: &TriageEntry) -> Option<&'a ChannelPath> {
        if let Some(issue) = book.issues.get(&entry.issue_id) {
            return Some(&issue.data.channel);
        }
        if let Some(deleted) = book.deleted.get(&entry.issue_id) {
            return Some(&deleted.channel);
        }
        if let Some(lock) = book.transfers.saga.lock_for_issue(&entry.issue_id) {
            return Some(&lock.issue.data.channel);
        }
        book.transfers
            .moved
            .get(&entry.issue_id)
            .map(|transfer| &transfer.channel)
    }

    async fn triage_decision_context(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        entry_id: &str,
    ) -> Result<(Book, TriageEntry, Caller, Board)> {
        Box::pin(self.wake_due_triage(board)).await?;
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let entry = book.triage.get(entry_id).cloned().ok_or(TriageError::Missing)?;
        let channel = Self::triage_entry_channel(&book, &entry).ok_or(TriageError::Missing)?;
        self.authorize_queue(&grants, &caller, channel)?;
        Ok((book, entry, caller, grants))
    }

    async fn present_triage_entry(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        mut entry: TriageEntry,
    ) -> Result<TriageEntry> {
        if let Some(decision) = entry.decision.as_mut()
            && decision.outcome == TriageState::Duplicate
        {
            decision.duplicate_of = match decision.duplicate_of.as_deref() {
                Some(canonical) => self.present_duplicate_target(board, callers, canonical).await?,
                None => None,
            };
        }
        Ok(entry)
    }

    pub async fn triage_for_issue_scoped(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        issue_id: &str,
    ) -> Result<Option<TriageEntry>> {
        Box::pin(self.wake_due_triage(board)).await?;
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let Some(issue) = book.issues.get(issue_id) else {
            return Ok(None);
        };
        self.authorize_queue(&grants, &caller, &issue.data.channel)?;
        let Some(entry) = book.triage.values().find(|entry| entry.issue_id == issue_id).cloned() else {
            return Ok(None);
        };
        self.present_triage_entry(board, callers, entry).await.map(Some)
    }

    pub async fn triage_for_issue(&self, board: &str, caller: &Caller, issue_id: &str) -> Result<Option<TriageEntry>> {
        let callers = OneBoard { board, caller };
        Box::pin(self.triage_for_issue_scoped(board, &callers, issue_id)).await
    }

    pub async fn list_triage_entries_scoped(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        view: TriageView,
    ) -> Result<Vec<TriageEntry>> {
        Box::pin(self.wake_due_triage(board)).await?;
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let now = crate::clock::clock_ms()?;
        let mut entries = Vec::new();
        for entry in book.triage.values() {
            let Some(issue) = book.issues.get(&entry.issue_id) else {
                continue;
            };
            let rights = grants.resolve(&caller.access, &issue.data.channel).permissions;
            if !rights.contains(&Permission::Read)
                || !(rights.contains(&Permission::Label) || rights.contains(&Permission::Manage))
            {
                continue;
            }
            let visible = match view {
                TriageView::Active => entry.is_pending_at(now),
                TriageView::Unassigned => entry.is_pending_at(now) && entry.reviewer.is_none(),
                TriageView::Snoozed => {
                    entry.state == TriageState::Snoozed && entry.snoozed_until_ms.is_some_and(|until| until > now)
                }
                TriageView::All => true,
            };
            if visible {
                entries.push(self.present_triage_entry(board, callers, entry.clone()).await?);
            }
        }
        entries.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
        Ok(entries)
    }

    pub async fn list_triage_entries(
        &self,
        board: &str,
        caller: &Caller,
        view: TriageView,
    ) -> Result<Vec<TriageEntry>> {
        let callers = OneBoard { board, caller };
        Box::pin(self.list_triage_entries_scoped(board, &callers, view)).await
    }

    /// Caller-filtered review requests for the Inbox integration. A request
    /// disappears on disposition or reassignment, and returns when a shared
    /// snooze comes due.
    pub async fn pending_review_requests_scoped(
        &self,
        board: &str,
        callers: &impl BoardCallers,
    ) -> Result<Vec<PendingReviewRequest>> {
        Box::pin(self.wake_due_triage(board)).await?;
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let now = crate::clock::clock_ms()?;
        let actor = caller.actor();
        let mut requests = Vec::new();
        for entry in book.triage.values() {
            if entry.reviewer.as_deref() != Some(actor.as_str()) || !entry.is_pending_at(now) {
                continue;
            }
            let Some(issue) = book.issues.get(&entry.issue_id) else {
                continue;
            };
            let rights = grants.resolve(&caller.access, &issue.data.channel).permissions;
            if !rights.contains(&Permission::Read)
                || !(rights.contains(&Permission::Label) || rights.contains(&Permission::Manage))
            {
                continue;
            }
            requests.push(PendingReviewRequest {
                board: board.to_owned(),
                issue_id: entry.issue_id.clone(),
                recipient: actor.clone(),
                triage_entry_id: entry.id.clone(),
                revision: entry.revision,
                requested_by: issue.author.clone(),
                preview: issue.data.body.chars().take(280).collect(),
            });
        }
        requests.sort_by(|a, b| a.triage_entry_id.cmp(&b.triage_entry_id));
        Ok(requests)
    }

    pub async fn pending_review_requests(&self, board: &str, caller: &Caller) -> Result<Vec<PendingReviewRequest>> {
        let callers = OneBoard { board, caller };
        Box::pin(self.pending_review_requests_scoped(board, &callers)).await
    }

    pub async fn take_triage_entry_scoped(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        entry_id: &str,
        expected: u64,
    ) -> Result<TriageEntry> {
        let (_, entry, caller, _) = self.triage_decision_context(board, callers, entry_id).await?;
        if entry.revision == expected
            && entry.state == TriageState::Pending
            && entry.reviewer.as_deref() == Some(caller.actor().as_str())
        {
            return Ok(entry);
        }
        let command = TriageCommand {
            entry_id: entry_id.to_owned(),
            expected,
            action: TriageAction::Take,
            board: self.board_state(board).await?,
            caller,
            verified_reviewer: None,
            verified_assignee: None,
            validated_canonical: None,
            now: crate::clock::clock_ms()?,
        };
        let applied = self
            .execute_triage(board, callers, entry_id, expected, command, keep_triage_attempt)
            .await?;
        ensure!(applied.applied, TriageError::AlreadyDecided);
        Ok(applied.entry)
    }

    pub async fn take_triage_entry(
        &self,
        board: &str,
        caller: &Caller,
        entry_id: &str,
        expected: u64,
    ) -> Result<TriageEntry> {
        let callers = OneBoard { board, caller };
        Box::pin(self.take_triage_entry_scoped(board, &callers, entry_id, expected)).await
    }

    pub async fn reassign_triage_entry_scoped<F, Fut>(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        entry_id: &str,
        expected: u64,
        reviewer: &str,
        resolve: F,
    ) -> Result<TriageEntry>
    where
        F: Fn(ChannelPath, String) -> Fut + Sync,
        Fut: std::future::Future<Output = Result<Option<Caller>>> + Send,
    {
        let (_, entry, caller, grants) = self.triage_decision_context(board, callers, entry_id).await?;
        ensure!(entry.decision.is_none(), TriageError::AlreadyDecided);
        let command = TriageCommand {
            entry_id: entry_id.to_owned(),
            expected,
            action: TriageAction::Reassign {
                reviewer: reviewer.to_owned(),
            },
            board: grants,
            caller,
            verified_reviewer: None,
            verified_assignee: None,
            validated_canonical: None,
            now: crate::clock::clock_ms()?,
        };
        let resolve = &resolve;
        let reviewer = reviewer.to_owned();
        let prepare = move |mut attempt: TriageAttempt, _| {
            let reviewer = reviewer.clone();
            async move {
                let target = resolve(attempt.issue.data.channel.clone(), reviewer)
                    .await?
                    .ok_or(TriageError::Invalid("triage reviewer"))?;
                attempt.command.verified_reviewer = Some(target.actor());
                Ok(attempt.command)
            }
        };
        let applied = self
            .execute_triage(board, callers, entry_id, expected, command, prepare)
            .await?;
        ensure!(applied.applied, TriageError::AlreadyDecided);
        Ok(applied.entry)
    }

    pub async fn reassign_triage_entry<F, Fut>(
        &self,
        board: &str,
        caller: &Caller,
        entry_id: &str,
        expected: u64,
        reviewer: &str,
        resolve: F,
    ) -> Result<TriageEntry>
    where
        F: Fn(ChannelPath, String) -> Fut + Sync,
        Fut: std::future::Future<Output = Result<Option<Caller>>> + Send,
    {
        let callers = OneBoard { board, caller };
        self.reassign_triage_entry_scoped(board, &callers, entry_id, expected, reviewer, resolve)
            .await
    }

    pub async fn snooze_triage_entry_scoped(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        entry_id: &str,
        expected: u64,
        until_ms: u64,
    ) -> Result<TriageEntry> {
        let (_, entry, caller, grants) = self.triage_decision_context(board, callers, entry_id).await?;
        ensure!(entry.decision.is_none(), TriageError::AlreadyDecided);
        let command = TriageCommand {
            entry_id: entry_id.to_owned(),
            expected,
            action: TriageAction::Snooze { until_ms },
            board: grants,
            caller,
            verified_reviewer: None,
            verified_assignee: None,
            validated_canonical: None,
            now: crate::clock::clock_ms()?,
        };
        let applied = self
            .execute_triage(board, callers, entry_id, expected, command, keep_triage_attempt)
            .await?;
        ensure!(applied.applied, TriageError::AlreadyDecided);
        Ok(applied.entry)
    }

    pub async fn snooze_triage_entry(
        &self,
        board: &str,
        caller: &Caller,
        entry_id: &str,
        expected: u64,
        until_ms: u64,
    ) -> Result<TriageEntry> {
        let callers = OneBoard { board, caller };
        Box::pin(self.snooze_triage_entry_scoped(board, &callers, entry_id, expected, until_ms)).await
    }

    pub async fn decline_triage_entry_scoped(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        entry_id: &str,
        expected: u64,
        reason: &str,
        key: Option<&str>,
    ) -> Result<TriageDecisionResult> {
        let (_, entry, caller, grants) = self.triage_decision_context(board, callers, entry_id).await?;
        if let Some(decision) = entry.decision.clone() {
            return Ok(TriageDecisionResult {
                entry: entry.clone(),
                decision,
                applied: false,
            });
        }
        let command = TriageCommand {
            entry_id: entry_id.to_owned(),
            expected,
            action: TriageAction::Decline {
                reason: reason.to_owned(),
                key: key.map(str::to_owned),
            },
            board: grants,
            caller,
            verified_reviewer: None,
            verified_assignee: None,
            validated_canonical: None,
            now: crate::clock::clock_ms()?,
        };
        let applied = self
            .execute_triage(board, callers, entry_id, expected, command, keep_triage_attempt)
            .await?;
        let entry = self.present_triage_entry(board, callers, applied.entry).await?;
        let decision = entry.decision.clone().ok_or(TriageError::Invalid("triage decision"))?;
        Ok(TriageDecisionResult {
            entry,
            decision,
            applied: applied.applied,
        })
    }

    pub async fn decline_triage_entry(
        &self,
        board: &str,
        caller: &Caller,
        entry_id: &str,
        expected: u64,
        reason: &str,
        key: Option<&str>,
    ) -> Result<TriageDecisionResult> {
        let callers = OneBoard { board, caller };
        Box::pin(self.decline_triage_entry_scoped(board, &callers, entry_id, expected, reason, key)).await
    }

    pub async fn accept_triage_entry_scoped<F, Fut>(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        request: AcceptTriage,
        verify_assignee: F,
    ) -> Result<TriageDecisionResult>
    where
        F: Fn(ChannelPath, String) -> Fut + Sync,
        Fut: std::future::Future<Output = Result<Option<Principal>>> + Send,
    {
        let (_, entry, caller, grants) = self.triage_decision_context(board, callers, &request.entry_id).await?;
        if let Some(decision) = entry.decision.clone() {
            return Ok(TriageDecisionResult {
                entry: entry.clone(),
                decision,
                applied: false,
            });
        }
        let command = TriageCommand {
            entry_id: request.entry_id.clone(),
            expected: request.expected,
            action: TriageAction::Accept {
                classification: request.classification.clone(),
                assignee: request.assignee.clone(),
                key: request.key.clone(),
            },
            board: grants,
            caller,
            verified_reviewer: None,
            verified_assignee: None,
            validated_canonical: None,
            now: crate::clock::clock_ms()?,
        };
        let verify_assignee = &verify_assignee;
        let assignee = request.assignee.clone();
        let prepare = move |mut attempt: TriageAttempt, _| {
            let assignee = assignee.clone();
            async move {
                let principal = verify_assignee(attempt.issue.data.channel.clone(), assignee)
                    .await?
                    .ok_or(TriageError::Invalid("triage assignee"))?;
                attempt.command.verified_assignee = Some(principal);
                Ok(attempt.command)
            }
        };
        let applied = self
            .execute_triage(board, callers, &request.entry_id, request.expected, command, prepare)
            .await?;
        let decision = applied
            .entry
            .decision
            .clone()
            .ok_or(TriageError::Invalid("triage decision"))?;
        Ok(TriageDecisionResult {
            entry: applied.entry,
            decision,
            applied: applied.applied,
        })
    }

    pub async fn accept_triage_entry<F, Fut>(
        &self,
        board: &str,
        caller: &Caller,
        request: AcceptTriage,
        verify_assignee: F,
    ) -> Result<TriageDecisionResult>
    where
        F: Fn(ChannelPath, String) -> Fut + Sync,
        Fut: std::future::Future<Output = Result<Option<Principal>>> + Send,
    {
        let callers = OneBoard { board, caller };
        self.accept_triage_entry_scoped(board, &callers, request, verify_assignee)
            .await
    }

    pub async fn duplicate_triage_entry(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        _caller: &Caller,
        request: DuplicateTriage,
    ) -> Result<TriageDecisionResult> {
        let (_, entry, caller, grants) = self.triage_decision_context(board, callers, &request.entry_id).await?;
        if let Some(decision) = entry.decision.clone() {
            let entry = self.present_triage_entry(board, callers, entry).await?;
            let decision = entry.decision.clone().unwrap_or(decision);
            return Ok(TriageDecisionResult {
                entry,
                decision,
                applied: false,
            });
        }
        let command = TriageCommand {
            entry_id: request.entry_id.clone(),
            expected: request.expected,
            action: TriageAction::Duplicate {
                target: request.target.clone(),
                key: request.key.clone(),
            },
            board: grants,
            caller,
            verified_reviewer: None,
            verified_assignee: None,
            validated_canonical: None,
            now: crate::clock::clock_ms()?,
        };
        let target = request.target.clone();
        let prepare = move |mut attempt: TriageAttempt, family| {
            let target = target.clone();
            async move {
                if let IssueStatus::Duplicate { canonical } = &attempt.issue.data.status {
                    self.readable_target(board, callers, canonical).await?;
                }
                let canonical = self.readable_target(board, callers, &target).await?;
                self.validate_duplicate_cycle(family, board, &attempt.issue.id, &canonical)
                    .await?;
                attempt.command.validated_canonical = Some(canonical);
                Ok(attempt.command)
            }
        };
        let applied = self
            .execute_triage(board, callers, &request.entry_id, request.expected, command, prepare)
            .await?;
        let decision = applied
            .entry
            .decision
            .clone()
            .ok_or(TriageError::Invalid("triage decision"))?;
        Ok(TriageDecisionResult {
            entry: applied.entry,
            decision,
            applied: applied.applied,
        })
    }
}
