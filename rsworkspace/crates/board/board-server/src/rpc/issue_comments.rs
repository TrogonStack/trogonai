use super::*;
use board_runtime::{
    access::Caller,
    lookup::{Lookups, comments::Comment},
};

fn page_size(value: u32) -> RpcResult<usize> {
    match value {
        0 => Ok(30),
        1..=100 => Ok(value as usize),
        _ => Err(invalid("page size exceeds 100")),
    }
}
fn comment_out(comment: Comment) -> RpcResult<api::IssueComment> {
    Ok(api::IssueComment {
        thread_id: comment.thread_id,
        issue_number: comment.issue_number,
        message: buffa::MessageField::some(message_out(&comment.message)?),
        created_cursor: comment.created_cursor.0,
        ..Default::default()
    })
}
impl Gateway {
    async fn comment(&self, board: &str, caller: &Caller, id: &str) -> RpcResult<Comment> {
        let index = Box::pin(Lookups::open(&self.store)).await.map_err(service_error)?;
        Box::pin(index.issue_comment(board, caller, id))
            .await
            .map_err(service_error)?
            .ok_or_else(|| missing("issue comment not found"))
    }
    pub(super) async fn handle_list_issue_comments(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueCommentsRequest>,
    ) -> ServiceResult<api::IssueCommentPage> {
        let req = input.to_owned_message();
        self.caller(&ctx, &req.board_id).await?;
        let index = Box::pin(Lookups::open(&self.store)).await.map_err(service_error)?;
        let (comments, next) = Box::pin(index.issue_comments(
            &req.board_id,
            req.after.map(Cursor).as_ref(),
            page_size(req.page_size)?,
            || async { Ok(self.caller(&ctx, &req.board_id).await?) },
        ))
        .await
        .map_err(service_error)?;
        Response::ok(api::IssueCommentPage {
            comments: comments.into_iter().map(comment_out).collect::<RpcResult<_>>()?,
            next_cursor: next.map(|cursor| cursor.0),
            ..Default::default()
        })
    }
    pub(super) async fn handle_get_issue_comment(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueCommentRequest>,
    ) -> ServiceResult<api::IssueComment> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        let comment = Box::pin(self.comment(&req.board_id, &caller, &req.comment_id)).await?;
        if comment.message.is_deleted() {
            return Err(missing("issue comment not found"));
        }
        Response::ok(comment_out(comment)?)
    }
    async fn change_comment(
        &self,
        ctx: &RequestContext,
        board: &str,
        id: &str,
        key: Option<String>,
        action: th::ThreadAction,
    ) -> ServiceResult<api::WriteResponse> {
        let caller = self.caller(ctx, board).await?;
        let comment = Box::pin(self.comment(board, &caller, id)).await?;
        let result = Box::pin(self.write_from_context(ctx, board, &caller, &comment.thread_id, key, action)).await?;
        Response::ok(write_out(result))
    }
    pub(super) async fn handle_update_issue_comment(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::UpdateIssueCommentRequest>,
    ) -> ServiceResult<api::WriteResponse> {
        let req = input.to_owned_message();
        let action = th::ThreadAction::Edit {
            id: req.comment_id.clone(),
            if_revision: req.if_revision,
            content: content(req.content.into_option())?,
        };
        Box::pin(self.change_comment(&ctx, &req.board_id, &req.comment_id, req.idempotency_key, action)).await
    }
    pub(super) async fn handle_delete_issue_comment(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteIssueCommentRequest>,
    ) -> ServiceResult<api::WriteResponse> {
        let req = input.to_owned_message();
        let action = th::ThreadAction::Delete {
            id: req.comment_id.clone(),
            if_revision: req.if_revision,
        };
        Box::pin(self.change_comment(&ctx, &req.board_id, &req.comment_id, req.idempotency_key, action)).await
    }
    pub(super) async fn handle_get_board_event(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetBoardEventRequest>,
    ) -> ServiceResult<api::Event> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        let event = Box::pin(Feed::new(&self.store).event_at(
            &req.board_id,
            &caller.access,
            &Cursor(req.cursor),
            || async { Ok(self.caller(&ctx, &req.board_id).await?.access) },
            &super::issue_relationships::RequestCallers(self, &ctx),
        ))
        .await
        .map_err(service_error)?
        .ok_or_else(|| missing("board event not found"))?;
        Response::ok(event_out(&req.board_id, event)?)
    }
    pub(super) async fn handle_list_milestone_labels(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListMilestoneLabelsRequest>,
    ) -> ServiceResult<api::MilestoneLabels> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        let size = page_size(req.page_size)?;
        let mut labels: Vec<_> = Box::pin(self.store.milestone_labels(&req.board_id, &caller, &req.milestone))
            .await
            .map_err(service_error)?
            .into_iter()
            .filter(|label| req.after_label.as_ref().is_none_or(|s| label > s))
            .take(size + 1)
            .collect();
        let next_after_label = (labels.len() > size).then(|| labels[size - 1].clone());
        labels.truncate(size);
        Response::ok(api::MilestoneLabels {
            labels,
            next_after_label,
            ..Default::default()
        })
    }
}
