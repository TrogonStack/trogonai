use super::*;

pub(crate) use super::SuggestionEvent;
pub(crate) use super::Suggestions;
pub use super::{Action, CloseReason, Command, Confidence, Proposal, State, Suggestion};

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

    pub(super) fn satisfied(&self, issue: &Issue) -> bool {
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

    pub(super) fn competes(&self, other: &Self) -> bool {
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

    pub(super) fn validate(
        &self,
        issue: &Issue,
        catalog: &board_domain::issue_catalog::Catalog,
    ) -> Result<(), IssueError> {
        if self.satisfied(issue) || matches!(self, Self::CloseIssue(_)) && !issue.is_open() {
            return Err(IssueError::Invalid("proposal already satisfied or issue closed"));
        }
        let next = issue.apply(&[self.change(issue, false)], issue.updated_at_ms)?;
        catalog.validate_issue(&next.data, Some(&issue.data))
    }
}

impl Suggestion {
    pub(super) fn resolve(&mut self, state: State, actor: &str, at: u64, revision: Option<u64>) {
        self.state = state;
        self.resolved_by = Some(actor.to_owned());
        self.resolved_at_ms = Some(at.max(self.created_at_ms));
        self.issue_event_revision = revision;
    }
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
        if self.thread_state(board, &issue.thread_id).await?.conversation.locked {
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
        if let Command::Approve(id) | Command::Dismiss(id) = &command {
            ensure!(crate::valid_id(id, "sug_"), IssueError::Invalid("suggestion id"));
        }
        let fingerprint: [u8; 32] = Sha256::digest(serde_json::to_vec(&command)?).into();
        let receipt = key.map(|k| Receipt {
            key: k.into(),
            fingerprint,
        });
        let new_id = format!("sug_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase());
        for _ in 0..10 {
            let family = self.issue_ledgers_last().await?;
            let head = self.stream.get_info().await?.state.last_sequence;
            let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            let grants = self.board_state(board).await?;
            let (book, at) = self.issue_book_at(board).await?;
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
            let mut links_duplicate = false;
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
                            root_attempt: None,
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
                        links_duplicate = mutation.validated_canonical.is_some();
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
            let prepared = Prepared { event };
            let committed = if links_duplicate {
                self.commit_in_family(board, &prepared, &actor, family).await?
            } else {
                self.commit_at(board, &prepared, &actor, at).await?
            };
            if committed {
                return Ok(item);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
