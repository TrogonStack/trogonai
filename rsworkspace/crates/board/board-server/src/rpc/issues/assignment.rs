use super::*;
use board_domain::board::{ChannelPath, Permission, Principal};
use board_runtime::access::Caller;
use connectrpc::{ConnectError, ErrorCode};

impl Gateway {
    async fn require_assignee_access(&self, board: &str, caller: &Caller, channel: &ChannelPath) -> RpcResult<()> {
        let rights = self
            .store
            .channel_access(board, &caller.access, channel)
            .await
            .map_err(service_error)?
            .permissions;
        if !rights.contains(&Permission::Read) {
            return Err(ConnectError::new(
                ErrorCode::PermissionDenied,
                "channel access required",
            ));
        }
        Ok(())
    }
    pub(super) async fn eligible_assignee(
        &self,
        board: &str,
        channel: &ChannelPath,
        id: &str,
    ) -> RpcResult<Option<(Caller, bool)>> {
        if id.trim().is_empty() || id.len() > 256 {
            return Err(invalid("invalid assignee identifier"));
        }
        let Some(target) = self.auth.assignment_identity(&self.store, board, id).await? else {
            return Ok(None);
        };
        let access = self
            .store
            .channel_access(board, &target.access, channel)
            .await
            .map_err(service_error)?
            .permissions;
        Ok(access
            .contains(&Permission::Read)
            .then(|| (target, access.contains(&Permission::Post))))
    }
    pub(in crate::rpc) async fn validate_issue_assignees(
        &self,
        board: &str,
        caller: &Caller,
        channel: &ChannelPath,
        ids: &BTreeSet<String>,
    ) -> RpcResult<BTreeSet<String>> {
        let mut workloads = BTreeSet::new();
        if !ids.is_empty() {
            self.require_assignee_access(board, caller, channel).await?;
        }
        for id in ids {
            let (principal, _) = self
                .eligible_assignee(board, channel, id)
                .await?
                .ok_or_else(|| invalid("assignee is ineligible for this channel"))?;
            if matches!(principal.access.principal, Principal::Workload(_)) {
                workloads.insert(id.clone());
            }
        }
        Ok(workloads)
    }
    pub(in crate::rpc) async fn handle_list_issue_assignees(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueAssigneesRequest>,
    ) -> ServiceResult<api::IssueAssigneePage> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let path = p.channel.parse().map_err(invalid)?;
        self.require_assignee_access(&p.board_id, &caller, &path).await?;
        let size = match p.page_size {
            0 => 30,
            1..=100 => p.page_size as usize,
            _ => return Err(invalid("page size exceeds 100")),
        };
        let mut assignees = Vec::new();
        for id in self.auth.assignment_ids().await? {
            if p.after_principal_id.as_ref().is_some_and(|end| id <= *end) {
                continue;
            }
            if let Some((principal, _)) = self.eligible_assignee(&p.board_id, &path, &id).await? {
                assignees.push(assignee_out(principal.access.principal));
                if assignees.len() > size {
                    break;
                }
            }
        }
        let next_after_principal_id = (assignees.len() > size).then(|| assignees[size - 1].principal_id.clone());
        assignees.truncate(size);
        Response::ok(api::IssueAssigneePage {
            assignees,
            next_after_principal_id,
            ..Default::default()
        })
    }
    pub(in crate::rpc) async fn handle_get_issue_assignee(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueAssigneeRequest>,
    ) -> ServiceResult<api::IssueAssignee> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let path = p.channel.parse().map_err(invalid)?;
        self.require_assignee_access(&p.board_id, &caller, &path).await?;
        let (principal, _) = self
            .eligible_assignee(&p.board_id, &path, &p.principal_id)
            .await?
            .ok_or_else(|| ConnectError::new(ErrorCode::NotFound, "eligible assignee not found"))?;
        Response::ok(assignee_out(principal.access.principal))
    }
    pub(in crate::rpc) async fn handle_assign_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::AssignIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let current = Box::pin(self.store.get_issue(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?;
        let (principal, can_post) = self
            .eligible_assignee(&p.board_id, &current.data.channel, &p.principal_id)
            .await?
            .ok_or_else(|| invalid("assignee is ineligible for this channel"))?;
        if p.enqueue && !current.is_open() {
            return Err(invalid("cannot hand off a closed issue"));
        }
        if p.enqueue && (!matches!(principal.access.principal, Principal::Workload(_)) || !can_post) {
            return Err(invalid("handoff requires a workload with channel posting access"));
        }
        let target = principal.actor();
        let key = super::key(&ctx, p.idempotency_key.as_deref())?;
        let issue = Box::pin(self.store.update_issue(
            &p.board_id,
            &caller,
            &p.issue_id,
            p.if_revision,
            vec![IssueChange::Assign {
                principal: principal.access.principal,
                enqueue: p.enqueue,
            }],
            key,
        ))
        .await
        .map_err(service_error)?;
        if p.enqueue {
            let caller = self.caller(&ctx, &p.board_id).await?;
            let eligible = self
                .eligible_assignee(&p.board_id, &current.data.channel, &p.principal_id)
                .await?;
            if !eligible.is_some_and(|(target, post)| post && matches!(target.access.principal, Principal::Workload(_)))
            {
                return Err(ConnectError::new(
                    ErrorCode::PermissionDenied,
                    "workload access changed",
                ));
            }
            let latest = Box::pin(self.store.get_issue(&p.board_id, &caller, &issue.id))
                .await
                .map_err(service_error)?;
            if !latest.is_open() || !latest.data.assignees.contains(&p.principal_id) {
                return Err(ConnectError::new(
                    ErrorCode::FailedPrecondition,
                    "handoff requires a current open assignment",
                ));
            }
            let action = board_domain::thread::ThreadAction::HandoffTask {
                assignee: target.clone(),
            };
            if let Err(e) = Box::pin(self.write_from_context(
                &ctx,
                &p.board_id,
                &caller,
                &issue.thread_id,
                p.idempotency_key,
                action,
            ))
            .await
            {
                if e.code != ErrorCode::FailedPrecondition {
                    return Err(e);
                }
                let thread = Box::pin(self.store.read_thread(&p.board_id, &caller, &issue.thread_id))
                    .await
                    .map_err(service_error)?;
                if !thread
                    .task()
                    .is_some_and(|task| task.workload_only() && task.assignee() == Some(target.as_str()))
                {
                    return Err(e);
                }
            }
        }
        Response::ok(issue_out(issue))
    }
}
fn assignee_out(principal: Principal) -> api::IssueAssignee {
    let (id, kind) = match principal {
        Principal::Person(id) => (id, api::IssueAssigneeKind::Person),
        Principal::Workload(id) => (id, api::IssueAssigneeKind::Workload),
    };
    api::IssueAssignee {
        principal_id: id.into(),
        kind: kind.into(),
        ..Default::default()
    }
}
