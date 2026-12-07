use super::*;

impl Request {
    fn create_data(&self) -> Option<&NewIssue> {
        match self {
            Self::Create(data)
            | Self::Clone { data, .. }
            | Self::CreateAssigned { data, .. }
            | Self::CreateForm { data, .. } => Some(data),
            Self::Update { .. } => None,
        }
    }
    pub(super) fn writes_tenant_values(&self) -> bool {
        match self {
            Self::Update { changes, .. } => changes
                .iter()
                .any(|change| matches!(change, IssueChange::TenantType(_) | IssueChange::TenantField { .. })),
            _ => self.create_data().is_some_and(|data| !data.tenant.empty()),
        }
    }
}
impl Store {
    pub(super) async fn validate_tenant_assignment(&self, head: u64, request: &Request, book: &Book) -> Result<()> {
        if !request.writes_tenant_values() {
            return Ok(());
        }
        let catalog = self.tenant_definitions_at(head).await?;
        if let Some(data) = request.create_data() {
            if let Some(id) = &data.tenant.issue_type {
                catalog.check_type(id)?;
            }
            for (id, v) in &data.tenant.fields {
                catalog.check_field(id, v)?;
            }
        } else if let Request::Update {
            id: issue_id, changes, ..
        } = request
        {
            let previous = &book.get(issue_id)?.data.tenant.fields;
            for change in changes {
                match change {
                    IssueChange::TenantType(Some(id)) => catalog.check_type(id)?,
                    IssueChange::TenantField { id, value: Some(v) } => {
                        catalog.check_field_update(id, v, previous.get(id))?
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub(super) async fn guarded_shared_issue(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        mut cmd: Mutation,
    ) -> Result<Issue> {
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            cmd.caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
            cmd.board = self.board_state(board).await?;
            let book = self.issue_book(board).await?;
            let clone_source = if let Request::Clone { source, data, .. } = &cmd.request {
                let issue = self
                    .authorized_clone_source(&source.board, &source.id, callers, &cmd.caller)
                    .await?;
                require_triage(&cmd.board, &cmd.caller, &data.channel, true)?;
                Some((issue, source.revision))
            } else {
                None
            };
            if let Request::Update { id, .. } = &cmd.request {
                let issue = book.get(id)?;
                if self.thread_state(board, &issue.id).await?.conversation.locked {
                    ensure!(
                        cmd.board
                            .resolve(&cmd.caller.access, &issue.data.channel)
                            .permissions
                            .contains(&Permission::Manage),
                        AccessError::Denied
                    );
                }
            }
            let event = Mutation::issue_event(&book, &cmd)?;
            if let Some((source, revision)) = clone_source {
                ensure!(source.revision == revision, IssueError::RevisionConflict);
                ensure!(source.is_open(), ClosedSource);
            }
            self.validate_tenant_assignment(head, &cmd.request, &book).await?;
            let ledger = event.ledger_event().map_err(IssueError::from)?;
            if self
                .append_board_event_at(
                    head,
                    format!("trogonai.board.v1.events.{board}.issue.issues"),
                    ledger.event_type()?,
                    &event.actor,
                    ledger.encode()?,
                )
                .await?
            {
                return Ok(event.issue.clone());
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
