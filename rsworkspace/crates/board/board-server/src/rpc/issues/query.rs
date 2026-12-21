use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::workflow::Workflow;
use board_domain::workflow_step::WorkflowStepId;
use connectrpc::{ConnectError, ErrorCode};
use sha2::{Digest, Sha256};

mod constants;
use constants::COLUMNS;

mod search;
mod tenant;

struct Page {
    issues: Vec<(String, api::Issue)>,
    totals: BTreeMap<i32, u64>,
    step_totals: BTreeMap<String, u64>,
    next: Option<String>,
    workflow: Workflow,
}
impl Page {
    fn response(self) -> api::IssuePage {
        api::IssuePage {
            issues: self.issues.into_iter().map(|(_, issue)| issue).collect(),
            next_page_token: self.next,
            ..Default::default()
        }
    }
    fn board(self) -> api::RepositoryBoard {
        let Self {
            issues,
            totals,
            step_totals,
            next,
            workflow,
        } = self;
        let mut cards: BTreeMap<i32, Vec<api::Issue>> = BTreeMap::new();
        let mut step_cards: BTreeMap<String, Vec<api::Issue>> = BTreeMap::new();
        for (_, issue) in issues {
            if let Some(step) = &issue.workflow_step_id {
                step_cards.entry(step.clone()).or_default().push(issue.clone());
            }
            cards.entry(issue.status.to_i32()).or_default().push(issue);
        }
        let columns = COLUMNS
            .into_iter()
            .map(|status| api::IssueColumn {
                status: status.into(),
                total: totals.get(&(status as i32)).copied().unwrap_or_default(),
                issues: cards.remove(&(status as i32)).unwrap_or_default(),
                ..Default::default()
            })
            .collect();
        let workflow_columns = workflow
            .active_steps()
            .into_iter()
            .map(|step| api::WorkflowColumn {
                step: Some(crate::rpc::workflow::step_out(&workflow, step, 0)).into(),
                total: step_totals.get(step.id.as_str()).copied().unwrap_or_default(),
                issues: step_cards.remove(step.id.as_str()).unwrap_or_default(),
                ..Default::default()
            })
            .collect();
        api::RepositoryBoard {
            columns,
            next_page_token: next,
            workflow_columns,
            ..Default::default()
        }
    }
}
struct IssueQuery {
    filter: api::IssueFilter,
    query: String,
    size: u32,
    token: Option<String>,
}
impl IssueQuery {
    fn select(
        &self,
        board: &str,
        principal: &str,
        operation: &str,
        issues: Vec<Issue>,
        workflow: Workflow,
    ) -> RpcResult<Page> {
        let workflows = BTreeMap::from([(board.to_owned(), workflow)]);
        self.select_located_with_workflows(
            board,
            principal,
            operation,
            issues.into_iter().map(|issue| (board.to_owned(), issue)).collect(),
            &workflows,
        )
    }

    fn select_located_with_workflows(
        &self,
        scope_board: &str,
        principal: &str,
        operation: &str,
        mut issues: Vec<(String, Issue)>,
        workflows: &BTreeMap<String, Workflow>,
    ) -> RpcResult<Page> {
        let (query, sort) = search::Query::parse(&self.query)?;
        let state = self
            .filter
            .state
            .as_known()
            .ok_or_else(|| invalid("unknown issue state"))?;
        if self
            .filter
            .statuses
            .iter()
            .any(|s| matches!(s.as_known(), None | Some(api::IssueStatus::Unspecified)))
        {
            return Err(invalid("unknown issue status"));
        }
        let fields = self
            .filter
            .fields
            .iter()
            .map(|(name, v)| Ok((name, field_in(v.clone())?)))
            .collect::<RpcResult<Vec<_>>>()?;
        let limit = match self.size {
            0 => 30,
            1..=100 => self.size as usize,
            _ => return Err(invalid("page size exceeds 100")),
        };
        let scope = serde_json::to_value((scope_board, principal, operation, &self.query, &self.filter))
            .map_err(|_| invalid("invalid search scope"))?;
        let fingerprint = URL_SAFE_NO_PAD.encode(Sha256::digest(scope.to_string().as_bytes()));
        let last = self
            .token
            .as_ref()
            .map(|token| {
                let error = || invalid("invalid page token for this query");
                let data = URL_SAFE_NO_PAD.decode(token).map_err(|_| error())?;
                if let Ok((2, digest, position)) = serde_json::from_slice::<(u8, String, (u64, u64, String))>(&data)
                    && digest == fingerprint
                {
                    return Ok(position);
                }
                if let Ok((1, digest, (time, number))) = serde_json::from_slice::<(u8, String, (u64, u64))>(&data)
                    && digest == fingerprint
                    && !scope_board.is_empty()
                {
                    return Ok((time, number, scope_board.to_owned()));
                }
                Err(error())
            })
            .transpose()?;
        let tenant_fields = self
            .filter
            .tenant_fields
            .iter()
            .map(|(id, v)| Ok((id, field_in(v.clone())?)))
            .collect::<RpcResult<Vec<_>>>()?;
        let step_filter = self
            .filter
            .workflow_step_ids
            .iter()
            .map(|id| {
                let id = WorkflowStepId::parse(id.clone()).map_err(invalid)?;
                if !workflows.values().any(|workflow| workflow.step(&id).is_some()) {
                    return Err(invalid("unknown workflow step"));
                }
                Ok(id)
            })
            .collect::<RpcResult<BTreeSet<_>>>()?;
        issues.retain(|(location, issue)| {
            let data = &issue.data;
            let workflow = workflows.get(location);
            let step_matches = step_filter.is_empty()
                || workflow.is_some_and(|workflow| {
                    workflow
                        .effective_step_id(issue)
                        .and_then(|id| workflow.canonical_step_id(&id))
                        .is_some_and(|actual| {
                            step_filter.iter().any(|target| {
                                workflow.canonical_step_id(target).unwrap_or_else(|| target.clone()) == actual
                            })
                        })
                });
            (state == api::IssueState::Unspecified || issue.is_open() == (state == api::IssueState::Open))
                && step_matches
                && (self.filter.statuses.is_empty()
                    || self
                        .filter
                        .statuses
                        .iter()
                        .any(|s| s.as_known() == Some(status_out(&data.status))))
                && self.filter.labels.iter().all(|s| data.labels.contains(s))
                && self.filter.assignees.iter().all(|s| data.assignees.contains(s))
                && self.filter.author.as_ref().is_none_or(|v| v == &issue.author)
                && self
                    .filter
                    .milestone
                    .as_ref()
                    .is_none_or(|v| Some(v) == data.milestone.as_ref())
                && self
                    .filter
                    .issue_type
                    .as_ref()
                    .is_none_or(|v| Some(v) == data.issue_type.as_ref())
                && self
                    .filter
                    .channel
                    .as_deref()
                    .is_none_or(|v| v == data.channel.as_str())
                && fields.iter().all(|(name, value)| {
                    data.fields
                        .get(*name)
                        .is_some_and(|actual| actual.matches_filter(value))
                })
                && query.matches(issue)
                && self
                    .filter
                    .tenant_type_id
                    .as_ref()
                    .is_none_or(|id| data.tenant.issue_type.as_ref() == Some(id))
                && tenant_fields.iter().all(|(id, v)| {
                    data.tenant
                        .fields
                        .get(*id)
                        .is_some_and(|actual| actual.matches_filter(v))
                })
        });
        let mut totals = BTreeMap::new();
        let mut step_totals = BTreeMap::new();
        for (location, issue) in &issues {
            *totals.entry(status_out(&issue.data.status) as i32).or_default() += 1;
            if let Some(step) = workflows
                .get(location)
                .and_then(|workflow| workflow.effective_step_id(issue))
            {
                *step_totals.entry(step.to_string()).or_default() += 1;
            }
        }
        if let Some((time, number, board)) = &last {
            issues.retain(|(location, issue)| (sort.key(issue), location) > ((*time, *number), board));
        }
        issues.sort_unstable_by(|(lboard, left), (rboard, right)| {
            (sort.key(left), lboard).cmp(&(sort.key(right), rboard))
        });
        let more = issues.len() > limit;
        issues.truncate(limit);
        let next = if let Some((location, issue)) = issues.last().filter(|_| more) {
            let (time, number) = sort.key(issue);
            let position = (time, number, location);
            let encoded = serde_json::to_vec(&(2u8, fingerprint, position))
                .map_err(|_| ConnectError::new(ErrorCode::Internal, "could not encode issue page cursor"))?;
            Some(URL_SAFE_NO_PAD.encode(encoded))
        } else {
            None
        };
        Ok(Page {
            issues: issues
                .into_iter()
                .map(|(location, mut issue)| {
                    issue.workflow_step_id = workflows
                        .get(&location)
                        .and_then(|workflow| workflow.effective_step_id(&issue));
                    (location, issue_out(issue))
                })
                .collect(),
            totals,
            step_totals,
            next,
            workflow: workflows.get(scope_board).cloned().unwrap_or_default(),
        })
    }
}
impl Gateway {
    async fn issue_page(
        &self,
        ctx: &RequestContext,
        board: &str,
        operation: &str,
        query: IssueQuery,
    ) -> RpcResult<Page> {
        let caller = self.caller(ctx, board).await?;
        let records = Box::pin(self.store.list_issues(board, &caller))
            .await
            .map_err(service_error)?;
        let workflow = self.store.board_workflow(board, &caller).await.map_err(service_error)?;
        query.select(board, &caller.actor(), operation, records, workflow)
    }
    pub(in crate::rpc) async fn handle_list_issues(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssuesRequest>,
    ) -> ServiceResult<api::IssuePage> {
        let p = input.to_owned_message();
        let state = match p.state.as_deref().unwrap_or("open") {
            "open" => api::IssueState::Open,
            "closed" => api::IssueState::Closed,
            "all" => api::IssueState::Unspecified,
            _ => return Err(invalid("state must be open, closed, or all")),
        };
        let filter = api::IssueFilter {
            state: state.into(),
            labels: p.label.into_iter().collect(),
            assignees: p.assignee.into_iter().collect(),
            milestone: p.milestone,
            issue_type: p.issue_type,
            channel: p.channel,
            author: p.author,
            ..Default::default()
        };
        let query = IssueQuery {
            filter,
            query: String::new(),
            size: p.page_size,
            token: p.page_token,
        };
        Response::ok(self.issue_page(&ctx, &p.board_id, "list", query).await?.response())
    }
    pub(in crate::rpc) async fn handle_search_issues(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SearchIssuesRequest>,
    ) -> ServiceResult<api::IssuePage> {
        let p = input.to_owned_message();
        let query = IssueQuery {
            filter: p.filter.into_option().unwrap_or_default(),
            query: p.query,
            size: p.page_size,
            token: p.page_token,
        };
        Response::ok(self.issue_page(&ctx, &p.board_id, "search", query).await?.response())
    }
    pub(in crate::rpc) async fn handle_get_repository_board(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetRepositoryBoardRequest>,
    ) -> ServiceResult<api::RepositoryBoard> {
        let p = input.to_owned_message();
        let query = IssueQuery {
            filter: p.filter.into_option().unwrap_or_default(),
            query: p.query,
            size: p.page_size,
            token: p.page_token,
        };
        Response::ok(self.issue_page(&ctx, &p.board_id, "board", query).await?.board())
    }
}

#[cfg(test)]
mod tests;
