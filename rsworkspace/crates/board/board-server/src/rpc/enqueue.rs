use super::*;

impl Gateway {
    pub(super) async fn handle_enqueue_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::EnqueueIssueRequest>,
    ) -> ServiceResult<api::WriteResponse> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        let issue = self
            .store
            .get_issue(&req.board_id, &caller, &req.issue_id)
            .await
            .map_err(service_error)?;
        let receipt = Box::pin(self.write_from_context(
            &ctx,
            &req.board_id,
            &caller,
            &issue.thread_id,
            req.idempotency_key,
            th::ThreadAction::AttachTask,
        ))
        .await?;
        Response::ok(task_write_out(receipt)?)
    }
}
