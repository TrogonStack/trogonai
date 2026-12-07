use super::*;
use board_domain::issue::FieldValue;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    SetType(String),
    AddLabel(String),
    AddField { name: String, value: FieldValue },
    AddAssignee(String),
    CloseIssue(CloseReason),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Completed,
    NotPlanned,
    Duplicate(String),
}

impl Action {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SetType(_) => "set_type",
            Self::AddLabel(_) => "add_label",
            Self::AddField { .. } => "add_field",
            Self::AddAssignee(_) => "add_assignee",
            Self::CloseIssue(_) => "close_issue",
        }
    }

    fn satisfied(&self, issue: &Issue) -> bool {
        match self {
            Self::SetType(name) => issue.data.issue_type.as_ref() == Some(name),
            Self::AddLabel(label) => issue.data.labels.contains(label),
            Self::AddField { name, value } => issue.data.fields.get(name) == Some(value),
            Self::AddAssignee(id) => issue.data.assignees.contains(id),
            Self::CloseIssue(reason) => match (reason, &issue.data.status) {
                (CloseReason::Completed, IssueStatus::Done) | (CloseReason::NotPlanned, IssueStatus::NotPlanned) => {
                    true
                }
                (CloseReason::Duplicate(id), IssueStatus::Duplicate { canonical }) => id == canonical,
                _ => false,
            },
        }
    }

    fn competes(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SetType(_), Self::SetType(_)) | (Self::CloseIssue(_), Self::CloseIssue(_)) => true,
            (Self::AddField { name: a, .. }, Self::AddField { name: b, .. }) => a == b,
            _ => self == other,
        }
    }

    fn change(&self, issue: &Issue, workload: bool) -> IssueChange {
        match self {
            Self::SetType(name) => IssueChange::IssueType(Some(name.clone())),
            Self::AddLabel(label) => {
                let mut labels = issue.data.labels.clone();
                labels.insert(label.clone());
                IssueChange::Labels(labels)
            }
            Self::AddField { name, value } => IssueChange::Field {
                name: name.clone(),
                value: Some(value.clone()),
            },
            Self::AddAssignee(id) => {
                let mut ids = issue.data.assignees.clone();
                ids.insert(id.clone());
                let workloads = workload.then(|| id.clone()).into_iter().collect();
                IssueChange::VerifiedAssignees { ids, workloads }
            }
            Self::CloseIssue(reason) => IssueChange::Status(match reason {
                CloseReason::Completed => IssueStatus::Done,
                CloseReason::NotPlanned => IssueStatus::NotPlanned,
                CloseReason::Duplicate(id) => IssueStatus::Duplicate { canonical: id.clone() },
            }),
        }
    }

    fn validate(&self, issue: &Issue, catalog: &board_domain::issue_catalog::Catalog) -> Result<(), IssueError> {
        if self.satisfied(issue) || matches!(self, Self::CloseIssue(_)) && !issue.is_open() {
            return Err(IssueError::Invalid("proposal already satisfied or issue closed"));
        }
        let next = issue.apply(&[self.change(issue, false)], issue.updated_at_ms)?;
        catalog.validate_issue(&next.data, Some(&issue.data))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Approved,
    Applied,
    Dismissed,
    Replaced,
    Invalidated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Proposal {
    pub action: Action,
    pub confidence: Option<Confidence>,
    pub rationale: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Suggestion {
    pub id: String,
    pub issue_id: String,
    pub actor_id: String,
    pub proposal: Proposal,
    pub created_at_ms: u64,
    pub state: State,
    pub resolved_by: Option<String>,
    pub resolved_at_ms: Option<u64>,
    pub issue_event_revision: Option<u64>,
}

impl Suggestion {
    fn resolve(&mut self, state: State, actor: &str, at: u64, revision: Option<u64>) {
        self.state = state;
        self.resolved_by = Some(actor.to_owned());
        self.resolved_at_ms = Some(at.max(self.created_at_ms));
        self.issue_event_revision = revision;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SuggestionEvent {
    pub(super) suggestion: Suggestion,
    pub(super) receipt: Option<Receipt>,
}

pub(super) type ActorReceipts = BTreeMap<String, BTreeMap<String, (Receipt, Suggestion)>>;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Suggestions {
    pub(super) by_issue: BTreeMap<String, BTreeMap<String, Suggestion>>,
    pub(super) receipts: BTreeMap<String, ActorReceipts>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TransferredSuggestion {
    pub(super) item: Suggestion,
    pub(super) retry: Option<(String, Receipt)>,
}

impl TransferredSuggestion {
    pub(super) fn apply(&self, suggestions: &mut Suggestions) {
        let item = &self.item;
        if let Some((actor, receipt)) = &self.retry {
            suggestions
                .receipts
                .entry(item.issue_id.clone())
                .or_default()
                .entry(actor.clone())
                .or_default()
                .insert(receipt.key.clone(), (receipt.clone(), item.clone()));
        } else {
            suggestions
                .by_issue
                .entry(item.issue_id.clone())
                .or_default()
                .insert(item.id.clone(), item.clone());
        }
    }
}

impl Suggestions {
    pub(super) fn remove(&mut self, issue: &str) {
        self.by_issue.remove(issue);
        self.receipts.remove(issue);
    }

    pub(super) fn transfer(
        &self,
        from: &str,
        to: &str,
        issue: &Issue,
        catalog: &board_domain::issue_catalog::Catalog,
        actor: &str,
    ) -> Result<Vec<TransferredSuggestion>> {
        let current = self
            .by_issue
            .get(&issue.id)
            .into_iter()
            .flat_map(|m| m.values())
            .map(|item| (item, None));
        let retries = self
            .receipts
            .get(&issue.id)
            .into_iter()
            .flat_map(|m| m.iter())
            .flat_map(|(actor, receipts)| {
                receipts
                    .values()
                    .map(move |(receipt, item)| (item, Some((actor.clone(), receipt.clone()))))
            });
        current
            .chain(retries)
            .map(|(item, retry)| {
                let mut item = item.clone();
                if let Action::CloseIssue(CloseReason::Duplicate(id)) = &mut item.proposal.action {
                    *id = crate::issue_relationships::IssueRef::parse(from, id)?.relative(to);
                }
                if retry.is_none()
                    && item.state == State::Pending
                    && item.proposal.action.validate(issue, catalog).is_err()
                {
                    item.resolve(State::Invalidated, actor, issue.updated_at_ms, Some(issue.revision));
                }
                Ok(TransferredSuggestion { item, retry })
            })
            .collect()
    }
    pub(super) fn apply(&mut self, event: &SuggestionEvent) {
        let item = &event.suggestion;
        let records = self.by_issue.entry(item.issue_id.clone()).or_default();
        let actor = item.resolved_by.as_ref().unwrap_or(&item.actor_id);
        if let Some(receipt) = &event.receipt {
            self.receipts
                .entry(item.issue_id.clone())
                .or_default()
                .entry(actor.clone())
                .or_default()
                .insert(receipt.key.clone(), (receipt.clone(), item.clone()));
        }
        for other in records.values_mut().filter(|other| {
            other.id != item.id
                && other.state == State::Pending
                && other.proposal.action.competes(&item.proposal.action)
        }) {
            match item.state {
                State::Pending if other.actor_id == item.actor_id => {
                    other.resolve(State::Replaced, actor, item.created_at_ms, None)
                }
                State::Approved => other.resolve(
                    State::Dismissed,
                    actor,
                    item.resolved_at_ms.unwrap_or(item.created_at_ms),
                    None,
                ),
                _ => {}
            }
        }
        records.insert(item.id.clone(), item.clone());
    }

    pub(super) fn on_issue(&mut self, before: Option<&Issue>, event: &IssueEvent) {
        if let Some(approval) = &event.approval {
            self.apply(approval);
        }
        if let Some(records) = self.by_issue.get_mut(&event.issue.id) {
            for item in records.values_mut().filter(|s| s.state == State::Pending) {
                let action = &item.proposal.action;
                if action.satisfied(&event.issue) && before.is_some_and(|i| !action.satisfied(i)) {
                    item.resolve(
                        State::Applied,
                        &event.actor,
                        event.issue.updated_at_ms,
                        Some(event.issue.revision),
                    );
                } else if matches!(action, Action::CloseIssue(_)) && !event.issue.is_open() {
                    item.resolve(
                        State::Invalidated,
                        &event.actor,
                        event.issue.updated_at_ms,
                        Some(event.issue.revision),
                    );
                }
            }
        }
    }

    pub(super) fn on_catalog(
        &mut self,
        catalog: &board_domain::issue_catalog::Catalog,
        issues: &BTreeMap<String, Issue>,
        actor: &str,
        at_ms: u64,
    ) {
        for (issue_id, records) in &mut self.by_issue {
            if let Some(issue) = issues.get(issue_id) {
                for item in records.values_mut().filter(|s| s.state == State::Pending) {
                    if item.proposal.action.validate(issue, catalog).is_err() {
                        item.resolve(State::Invalidated, actor, at_ms, None);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub enum Command {
    Propose(Proposal),
    Approve(String),
    Dismiss(String),
}

fn triage(board: &Board, caller: &Caller, issue: &Issue) -> Result<()> {
    let rights = board.resolve(&caller.access, &issue.data.channel).permissions;
    ensure!(rights.contains(&Permission::Read), IssueError::Missing);
    ensure!(
        rights.contains(&Permission::Label) || rights.contains(&Permission::Manage),
        AccessError::Denied
    );
    Ok(())
}

impl Store {
    async fn authorize_approval(
        &self,
        board: &str,
        grants: &Board,
        caller: &Caller,
        issue: &Issue,
        action: &Action,
    ) -> Result<()> {
        authorize_issue_update(grants, caller, issue, &[action.change(issue, false)])?;
        if self.thread_state(board, &issue.id).await?.conversation.locked {
            ensure!(
                grants
                    .resolve(&caller.access, &issue.data.channel)
                    .permissions
                    .contains(&Permission::Manage),
                AccessError::Denied
            );
        }
        Ok(())
    }

    pub async fn list_issue_suggestions(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        issue_id: &str,
        state: Option<State>,
        action: Option<&str>,
    ) -> Result<Vec<Suggestion>> {
        let book = self.issue_book(board).await?;
        let issue = book.get(issue_id)?;
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        triage(&self.board_state(board).await?, &caller, issue)?;
        ensure!(
            action.is_none_or(|a| matches!(
                a,
                "set_type" | "add_label" | "add_field" | "add_assignee" | "close_issue"
            )),
            IssueError::Invalid("suggestion action filter")
        );
        let mut visible = Vec::new();
        for item in book
            .suggestions
            .by_issue
            .get(&issue.id)
            .into_iter()
            .flat_map(|m| m.values())
            .filter(|s| state.is_none_or(|st| st == s.state) && action.is_none_or(|a| a == s.proposal.action.kind()))
        {
            if let Action::CloseIssue(CloseReason::Duplicate(id)) = &item.proposal.action
                && let Err(error) = self.readable_target(board, callers, id).await
            {
                if error.is::<AccessError>() || matches!(error.downcast_ref::<IssueError>(), Some(IssueError::Missing))
                {
                    continue;
                }
                return Err(error);
            }
            visible.push(item.clone());
        }
        Ok(visible)
    }

    pub async fn change_issue_suggestion<F, Fut>(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        issue_id: &str,
        command: Command,
        key: Option<&str>,
        verify_assignee: F,
    ) -> Result<Suggestion>
    where
        F: Fn(ChannelPath, String) -> Fut + Send + Sync,
        Fut: std::future::Future<Output = Result<bool>> + Send,
    {
        ensure!(
            key.is_none_or(|k| !k.trim().is_empty() && k.len() <= 512),
            IssueError::Invalid("idempotency key")
        );
        let fingerprint: [u8; 32] = Sha256::digest(serde_json::to_vec(&command)?).into();
        let receipt = key.map(|k| Receipt {
            key: k.into(),
            fingerprint,
        });
        let new_id = ulid::Ulid::new().to_string().to_ascii_lowercase();
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            let grants = self.board_state(board).await?;
            let book = self.issue_book(board).await?;
            let issue = book.get(issue_id)?;
            triage(&grants, &caller, issue)?;
            let actor = caller.actor();
            if let Some(k) = key
                && let Some((prior, original)) = book
                    .suggestions
                    .receipts
                    .get(&issue.id)
                    .and_then(|receipts| receipts.get(&actor))
                    .and_then(|items| items.get(k))
            {
                ensure!(prior.fingerprint == fingerprint, IssueError::KeyConflict);
                if matches!(command, Command::Approve(_)) {
                    self.authorize_approval(board, &grants, &caller, issue, &original.proposal.action)
                        .await?;
                }
                if let Action::CloseIssue(CloseReason::Duplicate(id)) = &original.proposal.action {
                    self.readable_target(board, callers, id).await?;
                }
                return Ok(original.clone());
            }
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
            let mut update = None;
            let item = match &command {
                Command::Propose(proposal) => {
                    let mut proposal = proposal.clone();
                    if let Action::CloseIssue(CloseReason::Duplicate(id)) = &mut proposal.action {
                        *id = self.readable_target(board, callers, id).await?;
                        self.validate_duplicate_cycle(head, board, &issue.id, id).await?;
                    }
                    ensure!(
                        proposal.rationale.as_ref().is_none_or(|s| s.len() <= 4096),
                        IssueError::Invalid("suggestion rationale")
                    );
                    proposal.action.validate(issue, &book.catalog)?;
                    if let Action::AddAssignee(id) = &proposal.action {
                        verify_assignee(issue.data.channel.clone(), id.clone()).await?;
                    }
                    Suggestion {
                        id: new_id.clone(),
                        issue_id: issue.id.clone(),
                        actor_id: actor.clone(),
                        proposal,
                        created_at_ms: now,
                        state: State::Pending,
                        resolved_by: None,
                        resolved_at_ms: None,
                        issue_event_revision: None,
                    }
                }
                Command::Approve(id) | Command::Dismiss(id) => {
                    let mut item = book
                        .suggestions
                        .by_issue
                        .get(&issue.id)
                        .and_then(|records| records.get(id))
                        .cloned()
                        .ok_or(IssueError::Missing)?;
                    let canonical = if let Action::CloseIssue(CloseReason::Duplicate(id)) = &item.proposal.action {
                        let canonical = self.readable_target(board, callers, id).await?;
                        if matches!(command, Command::Approve(_)) {
                            self.validate_duplicate_cycle(head, board, &issue.id, &canonical)
                                .await?;
                        }
                        Some(canonical)
                    } else {
                        None
                    };
                    ensure!(item.state == State::Pending, IssueError::RevisionConflict);
                    if matches!(command, Command::Approve(_)) {
                        let action = &item.proposal.action;
                        action.validate(issue, &book.catalog)?;
                        self.authorize_approval(board, &grants, &caller, issue, action).await?;
                        let workload = if let Action::AddAssignee(id) = action {
                            verify_assignee(issue.data.channel.clone(), id.clone()).await?
                        } else {
                            false
                        };
                        let mutation = Mutation {
                            validated_canonical: canonical,
                            request: Request::Update {
                                id: issue.id.clone(),
                                expected: Some(issue.revision),
                                changes: vec![action.change(issue, workload)],
                            },
                            caller,
                            board: grants,
                            create_id: String::new(),
                            now,
                            receipt: None,
                        };
                        let event = Mutation::issue_event(&book, &mutation)?;
                        item.resolve(State::Approved, &actor, now, Some(event.issue.revision));
                        update = Some(event);
                    } else {
                        item.resolve(State::Dismissed, &actor, now, None);
                    }
                    item
                }
            };
            let transition = SuggestionEvent {
                suggestion: item.clone(),
                receipt: receipt.clone(),
            };
            let event = if let Some(mut event) = update {
                event.approval = Some(Box::new(transition));
                event.ledger_event().map_err(IssueError::from)?
            } else {
                transition.ledger_event()
            };
            let kind = event.event_type()?;
            if self
                .append_board_event_at(
                    head,
                    format!("trogonai.board.v1.events.{board}.issue.issues"),
                    kind,
                    &actor,
                    event.encode()?,
                )
                .await?
            {
                return Ok(item);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
