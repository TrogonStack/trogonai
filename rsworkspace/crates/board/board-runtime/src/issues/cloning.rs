use super::*;
use board_domain::issue::FieldValue;
use board_domain::tenant_definitions::Assignments;

#[derive(Clone, Debug, Serialize)]
pub struct CloneSource {
    pub board: String,
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("only open issues can be cloned")]
pub struct ClosedSource;

#[derive(Clone, Debug, Serialize)]
pub struct CloneAssignments {
    pub default_status: bool,
    #[serde(skip)]
    pub candidates: BTreeMap<String, AccessContext>,
}

impl CloneAssignments {
    pub(super) fn apply(&self, board: &Board, data: &mut NewIssue) -> Result<(), IssueError> {
        let mut has_workload = false;
        for id in &data.assignees {
            let target = self
                .candidates
                .get(id)
                .filter(|access| can_read(board, access, &data.channel))
                .ok_or(IssueError::Invalid("assignee is ineligible for this channel"))?;
            has_workload |= matches!(target.principal, board_domain::board::Principal::Workload(_));
        }
        if self.default_status && !data.assignees.is_empty() {
            data.status.on_assignment(has_workload);
        }
        Ok(())
    }
}

pub(super) fn require_triage(board: &Board, who: &Caller, channel: &ChannelPath, create: bool) -> Result<()> {
    let rights = board.resolve(&who.access, channel).permissions;
    ensure!(
        rights.contains(&Permission::Read)
            && (rights.contains(&Permission::Label) || rights.contains(&Permission::Manage))
            && (!create || rights.contains(&Permission::Post)),
        AccessError::Denied
    );
    Ok(())
}

impl Store {
    pub(super) async fn authorized_clone_source(
        &self,
        board: &str,
        id: &str,
        callers: &impl BoardCallers,
        destination: &Caller,
    ) -> Result<Issue> {
        let who = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        ensure!(
            who.access.principal == destination.access.principal && who.actor() == destination.actor(),
            AccessError::Denied
        );
        let issue = self.issue_book(board).await?.get(id)?.clone();
        let board = self.board_state(board).await?;
        ensure!(can_read(&board, &who.access, &issue.data.channel), IssueError::Missing);
        require_triage(&board, &who, &issue.data.channel, false)?;
        Ok(issue)
    }

    pub async fn prepare_issue_clone(
        &self,
        board: &str,
        id: &str,
        destination: &str,
        channel: Option<ChannelPath>,
        callers: &impl BoardCallers,
    ) -> Result<(CloneSource, NewIssue)> {
        crate::board_id(board)?;
        crate::board_id(destination)?;
        let to = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
        let mut issue = self.authorized_clone_source(board, id, callers, &to).await?;
        if let Some(channel) = channel {
            issue.data.channel = channel;
        }
        require_triage(&self.board_state(destination).await?, &to, &issue.data.channel, true)?;
        ensure!(issue.is_open(), ClosedSource);
        let source = CloneSource {
            board: board.into(),
            id: issue.id.clone(),
            revision: issue.revision,
        };
        issue.data.status = IssueStatus::Backlog;
        if destination != board {
            transfers::metadata(
                &mut issue,
                &self.issue_book(board).await?.catalog,
                &self.issue_book(destination).await?.catalog,
            )?;
        }
        let catalog = self.tenant_definitions().await?;
        let mut tenant = std::mem::take(&mut issue.data.tenant);
        catalog.present(&mut tenant, issue.data.issue_type.is_some());
        tenant.fields.retain(|id, value| {
            if let FieldValue::MultiSelect(ids) = value
                && let Some(options) = tenant.selected_options.get(id)
            {
                ids.retain(|id| options.iter().any(|o| o.id == *id && !o.retired));
            }
            catalog.check_field(id, value).is_ok()
        });
        issue.data.tenant = Assignments {
            issue_type: tenant.issue_type,
            fields: tenant.fields,
            ..Default::default()
        };
        Ok((source, issue.data))
    }

    pub async fn clone_issue(
        &self,
        destination: &str,
        callers: &impl BoardCallers,
        source: CloneSource,
        data: NewIssue,
        assignments: CloneAssignments,
        key: &str,
    ) -> Result<Issue> {
        crate::board_id(&source.board)?;
        crate::board_id(destination)?;
        ensure!(
            !key.starts_with("board.form.") && source.revision > 0,
            IssueError::Invalid("clone revision or idempotency key")
        );
        let caller = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
        Box::pin(self.mutate_issue_scoped(
            destination,
            &caller,
            callers,
            Request::Clone {
                source,
                data,
                assignments,
            },
            Some(key),
        ))
        .await
    }
}
