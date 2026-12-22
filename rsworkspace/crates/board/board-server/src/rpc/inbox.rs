use super::*;
use api::dismiss_inbox_item_request::Target as DismissTarget;
use api::mark_inbox_read_request::Target as MarkReadTarget;
use api::set_inbox_reminder_request::Target as ReminderTarget;
use api::snooze_inbox_item_request::Target as SnoozeTarget;
use board_runtime::inbox::{InboxItemView, InboxReadOptions, InboxReasonView};

fn reason_out(value: InboxReasonView) -> api::InboxReason {
    api::InboxReason {
        kind: value.kind,
        source_id: value.source_id,
        actor: value.actor,
        comment_id: value.comment_id,
        cursor: value.cursor,
        preview: value.preview,
        occurred_at_ms: value.occurred_at_ms,
        revision: value.revision,
        ..Default::default()
    }
}

fn item_out(value: InboxItemView) -> api::InboxItem {
    api::InboxItem {
        issue_id: b::valid_issue_id(&value.issue_id).then_some(value.issue_id),
        issue_number: value.issue_number,
        title: value.title,
        revision: value.revision,
        unread: value.unread,
        dismissed: value.dismissed,
        snooze_until_ms: value.snooze_until_ms,
        preview: value.preview,
        link: value.link,
        thread_id: value.thread_id,
        comment_id: value.comment_id,
        reasons: value.reasons.into_iter().map(reason_out).collect(),
        ..Default::default()
    }
}

fn inbox_limit(limit: u32) -> RpcResult<usize> {
    match limit {
        0 => Ok(50),
        1..=100 => Ok(limit as usize),
        _ => Err(invalid("limit exceeds 100")),
    }
}

impl Gateway {
    async fn inbox_response(
        &self,
        board: &str,
        caller: &board_runtime::access::Caller,
        mut options: InboxReadOptions,
    ) -> ServiceResult<api::ReadInboxResponse> {
        if options.limit == 0 {
            options.limit = 100;
        }
        let now = board_runtime::inbox::now_ms().map_err(service_error)?;
        let view = self
            .store
            .read_inbox(board, caller, options, now)
            .await
            .map_err(service_error)?;
        Response::ok(api::ReadInboxResponse {
            unread_count: view.unread_count,
            items: view.items.into_iter().map(item_out).collect(),
            ..Default::default()
        })
    }

    pub(super) async fn handle_read_inbox(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReadInboxRequest>,
    ) -> ServiceResult<api::ReadInboxResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        self.store
            .sync_inbox(&p.board_id, &caller)
            .await
            .map_err(service_error)?;
        self.inbox_response(
            &p.board_id,
            &caller,
            InboxReadOptions {
                include_read: p.include_read,
                include_snoozed: p.include_snoozed,
                include_dismissed: p.include_dismissed,
                limit: inbox_limit(p.limit)?,
            },
        )
        .await
    }

    pub(super) async fn handle_mark_inbox_read(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::MarkInboxReadRequest>,
    ) -> ServiceResult<api::ReadInboxResponse> {
        let p = input.to_owned_message();
        let source = match p.target {
            Some(MarkReadTarget::IssueId(id)) if b::valid_issue_id(&id) => id,
            Some(MarkReadTarget::ThreadId(id)) if board_runtime::valid_thread_id(&id) => id,
            _ => return Err(invalid("invalid inbox target")),
        };
        let caller = self.caller(&ctx, &p.board_id).await?;
        self.store
            .acknowledge_inbox(&p.board_id, &caller, &source, p.through_revision, p.if_revision)
            .await
            .map_err(service_error)?;
        self.inbox_response(
            &p.board_id,
            &caller,
            InboxReadOptions {
                include_read: true,
                include_dismissed: true,
                include_snoozed: true,
                limit: 100,
            },
        )
        .await
    }

    pub(super) async fn handle_acknowledge_inbox(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::MarkInboxReadRequest>,
    ) -> ServiceResult<api::ReadInboxResponse> {
        Box::pin(self.handle_mark_inbox_read(ctx, input)).await
    }

    pub(super) async fn handle_dismiss_inbox_item(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DismissInboxItemRequest>,
    ) -> ServiceResult<api::ReadInboxResponse> {
        let p = input.to_owned_message();
        let source = match p.target {
            Some(DismissTarget::IssueId(id)) if b::valid_issue_id(&id) => id,
            Some(DismissTarget::ThreadId(id)) if board_runtime::valid_thread_id(&id) => id,
            _ => return Err(invalid("invalid inbox target")),
        };
        let caller = self.caller(&ctx, &p.board_id).await?;
        self.store
            .dismiss_inbox(&p.board_id, &caller, &source, p.through_revision, p.if_revision)
            .await
            .map_err(service_error)?;
        self.inbox_response(
            &p.board_id,
            &caller,
            InboxReadOptions {
                include_read: true,
                include_dismissed: true,
                include_snoozed: true,
                limit: 100,
            },
        )
        .await
    }

    pub(super) async fn handle_snooze_inbox_item(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SnoozeInboxItemRequest>,
    ) -> ServiceResult<api::ReadInboxResponse> {
        let p = input.to_owned_message();
        let source = match p.target {
            Some(SnoozeTarget::IssueId(id)) if b::valid_issue_id(&id) => id,
            Some(SnoozeTarget::ThreadId(id)) if board_runtime::valid_thread_id(&id) => id,
            _ => return Err(invalid("invalid inbox target")),
        };
        let caller = self.caller(&ctx, &p.board_id).await?;
        self.store
            .snooze_inbox(&p.board_id, &caller, &source, p.until_ms, p.if_revision)
            .await
            .map_err(service_error)?;
        self.inbox_response(
            &p.board_id,
            &caller,
            InboxReadOptions {
                include_read: true,
                include_dismissed: true,
                include_snoozed: true,
                limit: 100,
            },
        )
        .await
    }

    pub(super) async fn handle_set_inbox_reminder(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SetInboxReminderRequest>,
    ) -> ServiceResult<api::ReadInboxResponse> {
        let p = input.to_owned_message();
        let source = match p.target {
            Some(ReminderTarget::IssueId(id)) if b::valid_issue_id(&id) => id,
            Some(ReminderTarget::ThreadId(id)) if board_runtime::valid_thread_id(&id) => id,
            _ => return Err(invalid("invalid inbox target")),
        };
        let caller = self.caller(&ctx, &p.board_id).await?;
        if p.remind_at_ms == 0 {
            return Err(invalid("reminder time is required"));
        }
        let reminder_id = p
            .reminder_id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("reminder:{}:{}", source, p.remind_at_ms));
        self.store
            .set_inbox_reminder(&p.board_id, &caller, &source, &reminder_id, p.remind_at_ms)
            .await
            .map_err(service_error)?;
        self.inbox_response(
            &p.board_id,
            &caller,
            InboxReadOptions {
                include_read: true,
                include_dismissed: true,
                include_snoozed: true,
                limit: 100,
            },
        )
        .await
    }
}
