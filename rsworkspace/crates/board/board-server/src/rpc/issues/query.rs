use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use connectrpc::{ConnectError, ErrorCode};
use sha2::{Digest, Sha256};

const COLUMNS: [api::IssueStatus; 7] = [
    api::IssueStatus::Backlog,
    api::IssueStatus::Todo,
    api::IssueStatus::InProgress,
    api::IssueStatus::InReview,
    api::IssueStatus::Done,
    api::IssueStatus::NotPlanned,
    api::IssueStatus::Duplicate,
];

mod search;
mod tenant;

struct Page {
    issues: Vec<(String, api::Issue)>,
    totals: BTreeMap<i32, u64>,
    next: Option<String>,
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
        let mut cards: BTreeMap<i32, Vec<api::Issue>> = BTreeMap::new();
        for (_, issue) in self.issues {
            cards.entry(issue.status.to_i32()).or_default().push(issue);
        }
        let columns = COLUMNS
            .into_iter()
            .map(|status| api::IssueColumn {
                status: status.into(),
                total: self.totals.get(&(status as i32)).copied().unwrap_or_default(),
                issues: cards.remove(&(status as i32)).unwrap_or_default(),
                ..Default::default()
            })
            .collect();
        api::RepositoryBoard {
            columns,
            next_page_token: self.next,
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
    fn select(&self, board: &str, principal: &str, operation: &str, issues: Vec<Issue>) -> RpcResult<Page> {
        self.select_located(
            board,
            principal,
            operation,
            issues.into_iter().map(|issue| (board.to_owned(), issue)).collect(),
        )
    }
    fn select_located(
        &self,
        scope_board: &str,
        principal: &str,
        operation: &str,
        mut issues: Vec<(String, Issue)>,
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
        issues.retain(|(_, issue)| {
            let data = &issue.data;
            (state == api::IssueState::Unspecified || issue.is_open() == (state == api::IssueState::Open))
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
        for (_, issue) in &issues {
            *totals.entry(status_out(&issue.data.status) as i32).or_default() += 1;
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
                .map(|(location, issue)| (location, issue_out(issue)))
                .collect(),
            totals,
            next,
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
        query.select(board, &caller.actor(), operation, records)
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
mod tests {
    use super::*;
    #[test]
    fn pagination_uses_issue_number_to_break_each_timestamp_tie() {
        let issues: Vec<_> = (1..=4)
            .map(|number| Issue {
                silent_mentions: Default::default(),
                attachments: Vec::new(),
                attachment_origin: None,
                pinned: false,
                reopened_at_ms: None,
                id: format!("thread-{number}"),
                number,
                revision: 1,
                author: "ada".into(),
                created_at_ms: 100,
                updated_at_ms: if number == 1 { 200 } else { 100 },
                data: NewIssue {
                    tenant: Default::default(),
                    channel: "dev".parse().unwrap(),
                    title: "build".into(),
                    body: String::new(),
                    status: IssueStatus::Backlog,
                    assignees: Default::default(),
                    labels: Default::default(),
                    issue_type: None,
                    milestone: None,
                    fields: Default::default(),
                },
            })
            .collect();
        let mut across = IssueQuery {
            filter: Default::default(),
            query: "sort:created-asc".into(),
            size: 1,
            token: None,
        };
        let located = vec![
            ("board-b".to_owned(), issues[0].clone()),
            ("board-a".to_owned(), issues[0].clone()),
        ];
        let first = across.select_located("", "ada", "discover", located.clone()).unwrap();
        assert_eq!(first.issues[0].0, "board-a");
        across.token = first.next;
        let second = across.select_located("", "ada", "discover", located).unwrap();
        assert_eq!(second.issues[0].0, "board-b");
        assert!(second.next.is_none());
        for (sort, expected) in [
            ("created-asc", [1, 2, 3, 4]),
            ("created-desc", [4, 3, 2, 1]),
            ("updated-asc", [2, 3, 4, 1]),
            ("updated-desc", [1, 4, 3, 2]),
        ] {
            let mut query = IssueQuery {
                query: format!("sort:{sort}"),
                filter: Default::default(),
                size: 1,
                token: None,
            };
            for n in expected {
                let result = query.select("repository", "ada", "search", issues.clone()).unwrap();
                assert_eq!(result.issues.len(), 1);
                assert_eq!(result.issues[0].1.number, n);
                query.token = result.next;
            }
            assert!(query.token.is_none());
        }
    }
}
