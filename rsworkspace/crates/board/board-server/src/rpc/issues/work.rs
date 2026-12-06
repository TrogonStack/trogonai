use super::{Gateway, api, invalid, service_error};
use board_domain::board::Principal;
use board_runtime::issues::work::{LinkRequest, LinkedWork, WorkKind, WorkState};
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

fn wire(work: LinkedWork) -> api::LinkedIssueWork {
    let (assignee, workload) = match work.assignee {
        Principal::Person(id) => (id.into(), false),
        Principal::Workload(id) => (id.into(), true),
    };
    api::LinkedIssueWork {
        issue_id: work.issue_id,
        task_id: work.task_id,
        kind: match work.kind {
            WorkKind::Review => "review",
            WorkKind::Execution => "execution",
        }
        .into(),
        closes_issue: work.closes_issue,
        state: match work.state {
            WorkState::Active => "active",
            WorkState::Completed => "completed",
            WorkState::Accepted => "accepted",
            WorkState::Closed => "closed",
            WorkState::Failed => "failed",
            WorkState::Canceled => "canceled",
            WorkState::Superseded => "superseded",
        }
        .into(),
        assignee,
        workload,
        requested_by: work.requested_by,
        issue_revision: work.issue_revision,
        completed_epoch: work.completed_epoch,
        ..Default::default()
    }
}
impl Gateway {
    pub(in crate::rpc) async fn handle_link_issue_work(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::LinkIssueWorkRequest>,
    ) -> ServiceResult<api::LinkedIssueWork> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let board = p.board_id.as_str();
        let kind = match p.kind.as_str() {
            "review" => WorkKind::Review,
            "execution" => WorkKind::Execution,
            _ => return Err(invalid("unknown linked work kind")),
        };
        let link = Box::pin(self.store.link_issue_work(
            board,
            &caller,
            LinkRequest {
                issue_id: &p.issue_id,
                task_id: &p.task_id,
                kind,
                closes_issue: p.closes_issue,
                if_revision: p.if_revision,
            },
            |issue_channel, task_channel, id| async move {
                let id = id.replace("%2B", "+").replace("%25", "%");
                let (assignee, can_post) = self
                    .eligible_assignee(board, &issue_channel, &id)
                    .await?
                    .ok_or_else(|| invalid("linked assignee cannot access issue"))?;
                if !can_post {
                    return Err(invalid("linked assignee requires issue posting access").into());
                }
                if task_channel != issue_channel
                    && !self
                        .eligible_assignee(board, &task_channel, &id)
                        .await?
                        .is_some_and(|(c, post)| post && c.access.principal == assignee.access.principal)
                {
                    return Err(invalid("linked assignee cannot work on task").into());
                }
                Ok(assignee)
            },
        ))
        .await
        .map_err(service_error)?;
        Response::ok(wire(link))
    }

    pub(in crate::rpc) async fn handle_list_issue_work(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueWorkRequest>,
    ) -> ServiceResult<api::IssueWorkList> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let items = Box::pin(self.store.list_issue_work(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?
            .into_iter()
            .map(wire)
            .collect();
        Response::ok(api::IssueWorkList {
            items,
            ..Default::default()
        })
    }
}
