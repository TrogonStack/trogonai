use super::{Gateway, RpcResult, api, event_out, invalid, service_error};
use board_domain::{
    conversation::ConversationAction as Action,
    thread::{ThreadAction, ThreadError, ThreadState},
};
use board_runtime::{
    access::Caller,
    feed::{Cursor, EventFilter, Feed},
};
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

impl Gateway {
    async fn collaboration_state(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        state: ThreadState,
    ) -> ServiceResult<api::IssueCollaboration> {
        let subscribed = self
            .store
            .subscription(board, caller, id)
            .await
            .map_err(service_error)?
            .is_some();
        let actor = caller.actor();
        let data = state.conversation;
        let mut reactions = Vec::new();
        for (message_id, entries) in data.reactions {
            for (content, users) in entries {
                reactions.push(api::IssueReactionCount {
                    message_id: message_id.clone(),
                    content,
                    viewer_reacted: users.contains(&actor),
                    count: u32::try_from(users.len()).map_err(|_| invalid("reaction count overflow"))?,
                    ..Default::default()
                });
            }
        }
        Response::ok(api::IssueCollaboration {
            locked: data.locked,
            lock_reason: data.lock_reason,
            pinned_message_ids: data.pinned,
            reactions,
            subscribed,
            ..Default::default()
        })
    }
    pub(super) async fn handle_get_issue_collaboration(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueRequest>,
    ) -> ServiceResult<api::IssueCollaboration> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let (id, state) = Box::pin(self.store.discussion(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?;
        self.collaboration_state(&p.board_id, &caller, &id, state).await
    }
    pub(super) async fn handle_change_issue_collaboration(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ChangeIssueCollaborationRequest>,
    ) -> ServiceResult<api::IssueCollaboration> {
        use api::change_issue_collaboration_request::Action as Wire;
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let (id, _) = Box::pin(self.store.discussion(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?;
        let action = match p.action.ok_or_else(|| invalid("collaboration action required"))? {
            Wire::Lock(s) => Action::Lock { reason: s.reason },
            Wire::Unlock(_) => Action::Unlock,
            Wire::PinMessageId(message) => Action::Pin { message },
            Wire::UnpinMessageId(message) => Action::Unpin { message },
            Wire::AddReaction(v) => Action::AddReaction {
                message: v.message_id,
                content: v.content,
            },
            Wire::RemoveReaction(v) => Action::RemoveReaction {
                message: v.message_id,
                content: v.content,
            },
        };
        let key = super::issues::key(&ctx, p.idempotency_key.as_deref())?.map(str::to_owned);
        if let Err(e) =
            Box::pin(
                self.store
                    .write_message(&p.board_id, &caller, &id, key, ThreadAction::Collaborate(action)),
            )
            .await
            && !e
                .chain()
                .any(|c| matches!(c.downcast_ref::<ThreadError>(), Some(ThreadError::NoChange)))
        {
            return Err(service_error(e));
        }
        let state = Box::pin(self.store.read_thread(&p.board_id, &caller, &id))
            .await
            .map_err(service_error)?;
        self.collaboration_state(&p.board_id, &caller, &id, state).await
    }
    pub(super) async fn handle_set_issue_subscription(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SetIssueSubscriptionRequest>,
    ) -> ServiceResult<api::IssueCollaboration> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let (id, state) = Box::pin(self.store.discussion(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?;
        Box::pin(self.store.set_subscription(&p.board_id, &caller, &id, p.subscribed))
            .await
            .map_err(service_error)?;
        self.collaboration_state(&p.board_id, &caller, &id, state).await
    }
    pub(super) async fn handle_read_issue_notifications(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReadIssueNotificationsRequest>,
    ) -> ServiceResult<api::ReadEventsResponse> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let limit = match p.limit {
            0 => 30,
            1..=100 => p.limit as usize,
            _ => return Err(invalid("limit exceeds 100")),
        };
        let (id, _) = Box::pin(self.store.discussion(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?;
        let start = Box::pin(
            self.store
                .notification_cursor(&p.board_id, &caller, &id, p.after.map(Cursor)),
        )
        .await
        .map_err(service_error)?;
        let filter = EventFilter {
            thread: Some(id.clone()),
            ..Default::default()
        };
        let events = Box::pin(Feed::new(&self.store).read_scoped(
            &p.board_id,
            &caller.access,
            board_runtime::feed::FeedPage {
                after: Some(&start),
                limit,
            },
            &filter,
            || async {
                let actor = self.caller(&ctx, &p.board_id).await?;
                Box::pin(
                    self.store
                        .notification_cursor(&p.board_id, &actor, &id, Some(start.clone())),
                )
                .await?;
                Ok(actor.access)
            },
            Some(&super::issue_relationships::RequestCallers(self, &ctx)),
        ))
        .await
        .map_err(service_error)?;
        let cursor = events.last().map_or(start.0, |e| e.cursor.0.clone());
        let events = events
            .into_iter()
            .map(|e| event_out(&p.board_id, e))
            .collect::<RpcResult<_>>()?;
        Response::ok(api::ReadEventsResponse {
            events,
            cursor,
            ..Default::default()
        })
    }
}
