use super::*;
use api::IssueInboxScope as Scope;
use board_domain::board::Principal;
use board_runtime::access::Caller;

fn principal_id(caller: &Caller) -> String {
    match &caller.access.principal {
        Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
    }
}

impl Gateway {
    async fn visible_in_inbox(
        &self,
        inbox: api::IssueInboxScope,
        board: &str,
        caller: &Caller,
        issue: &Issue,
    ) -> RpcResult<bool> {
        Ok(match inbox {
            Scope::All | Scope::Unspecified => true,
            Scope::Assigned => issue.data.assignees.contains(&principal_id(caller)),
            Scope::Created => issue.author == caller.actor(),
            Scope::Subscribed => Box::pin(self.store.subscription(board, caller, &issue.thread_id))
                .await
                .map_err(service_error)?
                .is_some(),
            Scope::Mentioned => {
                let actor = caller.actor();

                let thread = Box::pin(self.store.read_thread(board, caller, &issue.thread_id))
                    .await
                    .map_err(service_error)?;
                (!issue.silent_mentions.contains(&actor)
                    && (board_domain::thread::mentioned_handles(&issue.data.body).contains(&actor)
                        || board_domain::thread::mentioned_handles(&issue.data.title).contains(&actor)))
                    || thread.messages().any(|message| {
                        message.id != issue.thread_id && !message.is_deleted() && message.mentions.contains(&actor)
                    })
            }
        })
    }
    pub(in crate::rpc) async fn handle_discover_issues(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DiscoverIssuesRequest>,
    ) -> ServiceResult<api::DiscoveredIssuePage> {
        let request = input.to_owned_message();
        let principal = self.caller(&ctx, "").await?;
        let inbox = request
            .inbox
            .as_known()
            .ok_or_else(|| invalid("unknown issue inbox scope"))?;
        let selection = IssueQuery {
            query: request.query,
            filter: request.filter.into_option().unwrap_or_default(),
            size: request.page_size,
            token: request.page_token,
        };
        let mut records = Vec::new();
        let mut names = BTreeMap::new();
        let mut workflows = BTreeMap::new();
        for board in self.store.tenant_board_ids().await.map_err(service_error)? {
            let caller = self.caller(&ctx, &board).await?;
            workflows.insert(
                board.clone(),
                self.store
                    .board_workflow(&board, &caller)
                    .await
                    .map_err(service_error)?,
            );
            let visible = Box::pin(self.store.list_issues(&board, &caller))
                .await
                .map_err(service_error)?;
            for issue in visible {
                if self.visible_in_inbox(inbox, &board, &caller, &issue).await? {
                    records.push((board.clone(), issue));
                }
            }
        }
        let page = selection.select_located_with_workflows(
            "",
            &principal.actor(),
            &format!("discover:{inbox:?}"),
            records,
            &workflows,
        )?;
        let mut issues = Vec::with_capacity(page.issues.len());
        for (board_id, issue) in page.issues {
            if !names.contains_key(&board_id) {
                let board = self.store.board_state(&board_id).await.map_err(service_error)?;
                names.insert(board_id.clone(), board.name().unwrap_or_default().to_owned());
            }
            issues.push(api::DiscoveredIssue {
                board_name: names[&board_id].clone(),
                board_id,
                issue: buffa::MessageField::some(issue),
                ..Default::default()
            });
        }
        Response::ok(api::DiscoveredIssuePage {
            issues,
            next_page_token: page.next,
            ..Default::default()
        })
    }
}
