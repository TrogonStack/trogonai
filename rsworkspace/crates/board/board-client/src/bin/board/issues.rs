#[path = "issues/artifacts.rs"]
mod artifacts;
#[path = "issues/catalog.rs"]
mod catalog;
#[path = "issues/collaboration.rs"]
mod collaboration;
#[path = "issues/comments.rs"]
mod comments;
#[path = "issues/definitions.rs"]
mod definitions;
#[path = "issues/forms.rs"]
mod forms;
#[path = "issues/relationships.rs"]
mod relationships;
#[path = "issues/suggestions.rs"]
mod suggestions;

use anyhow::{Context, Result, ensure};
use board_client::{BoardClient, board::v1 as api};
use buffa::Map;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Status {
    Backlog,
    Todo,
    InProgress,
    InReview,
    Done,
    NotPlanned,
    Duplicate,
}
impl From<Status> for api::IssueStatus {
    fn from(v: Status) -> Self {
        match v {
            Status::Backlog => Self::Backlog,
            Status::Todo => Self::Todo,
            Status::InProgress => Self::InProgress,
            Status::InReview => Self::InReview,
            Status::Done => Self::Done,
            Status::NotPlanned => Self::NotPlanned,
            Status::Duplicate => Self::Duplicate,
        }
    }
}
#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Reason {
    Completed,
    NotPlanned,
    Duplicate,
}
#[derive(Clone, Copy, ValueEnum)]
pub(super) enum State {
    Open,
    Closed,
    All,
}
impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
    fn wire(self) -> api::IssueState {
        match self {
            Self::Open => api::IssueState::Open,
            Self::Closed => api::IssueState::Closed,
            Self::All => api::IssueState::Unspecified,
        }
    }
}
#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Inbox {
    All,
    Assigned,
    Created,
    Mentioned,
    Subscribed,
}
impl From<Inbox> for api::IssueInboxScope {
    fn from(value: Inbox) -> Self {
        match value {
            Inbox::All => Self::All,
            Inbox::Assigned => Self::Assigned,
            Inbox::Created => Self::Created,
            Inbox::Mentioned => Self::Mentioned,
            Inbox::Subscribed => Self::Subscribed,
        }
    }
}
#[derive(Args, Default)]
pub(super) struct Page {
    #[arg(long,default_value_t=30,value_parser=clap::value_parser!(u32).range(1..=100))]
    page_size: u32,
    #[arg(long)]
    page_token: Option<String>,
}
#[derive(Args, Default)]
pub(super) struct Properties {
    #[arg(long = "tenant-type", value_name = "ID")]
    tenant_type_id: Option<String>,
    #[arg(long = "tenant-field", value_name = "ID=JSON")]
    tenant_fields: Vec<String>,
    #[arg(long = "label")]
    label: Vec<String>,
    #[arg(long = "assignee")]
    assignee: Vec<String>,
    #[arg(long)]
    milestone: Option<String>,
    #[arg(long = "type")]
    issue_type: Option<String>,
    #[arg(
        long = "field",
        value_name = "NAME=JSON",
        help = "Typed value, e.g. Priority={\"singleSelect\":\"High\"}"
    )]
    fields: Vec<String>,
}
fn fields(values: Vec<String>) -> Result<Map<String, api::IssueField>> {
    let mut fields = Map::default();
    for input in values {
        let (name, value) = input.split_once('=').context("issue field needs NAME=JSON")?;
        ensure!(!name.is_empty(), "empty issue field name");
        let value = serde_json::from_str(value).context("expected typed issue field JSON")?;
        ensure!(
            fields.insert(name.into(), value).is_none(),
            "duplicate issue field name"
        );
    }
    Ok(fields)
}
#[derive(Args, Default)]
pub(super) struct Search {
    #[arg(default_value = "")]
    query: String,
    #[arg(long)]
    state: Option<State>,
    #[arg(long, value_enum)]
    status: Vec<Status>,
    #[arg(long)]
    author: Option<String>,
    #[arg(long)]
    channel: Option<String>,
    #[command(flatten)]
    properties: Properties,
    #[command(flatten)]
    page: Page,
}
impl Search {
    fn parts(self) -> Result<(String, api::IssueFilter, Page)> {
        let p = self.properties;
        Ok((
            self.query,
            api::IssueFilter {
                state: self.state.unwrap_or(State::All).wire().into(),
                statuses: self
                    .status
                    .into_iter()
                    .map(|v| api::IssueStatus::from(v).into())
                    .collect(),
                author: self.author,
                channel: self.channel,
                labels: p.label,
                assignees: p.assignee,
                milestone: p.milestone,
                issue_type: p.issue_type,
                fields: fields(p.fields)?,
                tenant_type_id: p.tenant_type_id,
                tenant_fields: fields(p.tenant_fields)?,
                ..Default::default()
            },
            self.page,
        ))
    }
}
#[derive(Subcommand)]
pub(super) enum Operation {
    /// Remove an issue from Board and retain its manager-only deletion record.
    Delete {
        issue: String,
        #[arg(long)]
        if_revision: u64,
    },
    /// Read a manager-only issue deletion record.
    Deletion {
        issue: String,
    },
    /// Link an assigned task as execution or requested review work.
    LinkWork {
        issue: String,
        task: String,
        #[arg(value_parser=["execution","review"])]
        kind: String,
        #[arg(long)]
        closes_issue: bool,
        #[arg(long)]
        if_revision: u64,
    },
    /// List this issue's visible linked tasks and their outcomes.
    Work {
        issue: String,
    },
    /// Print an editable clone proposal as protobuf JSON.
    PrepareClone {
        issue: String,
        destination_board: String,
        #[arg(long)]
        channel: Option<String>,
    },
    /// Submit an edited proposal with the destination creation key.
    Clone {
        file: std::path::PathBuf,
    },
    Transfer {
        issue: String,
        destination_board: String,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    Location {
        issue: String,
    },
    /// Manage issue types and field definitions shared across the tenant.
    Definitions {
        #[command(subcommand)]
        operation: definitions::Operation,
    },
    /// Discover visible issues across repositories in the authenticated tenant.
    #[command(alias = "inbox")]
    Discover {
        #[arg(long, value_enum, default_value = "all")]
        inbox: Inbox,
        #[command(flatten)]
        search: Search,
    },
    /// List eligible people and workloads, or check a specific principal.
    Assignees {
        channel: String,
        principal: Option<String>,
        #[arg(long, default_value_t = 30)]
        page_size: u32,
        #[arg(long)]
        after: Option<String>,
    },
    /// Add a verified assignee and optionally hand work to that workload.
    Assign {
        issue: String,
        principal: String,
        #[arg(long)]
        enqueue: bool,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    /// Manage issue templates and submit a versioned form.
    Forms {
        #[command(subcommand)]
        operation: forms::Operation,
    },
    /// Propose or review changes to an issue.
    Suggestions {
        #[command(subcommand)]
        operation: suggestions::Operation,
    },
    /// Read and manage issue comments across this board.
    Comments {
        #[command(subcommand)]
        operation: comments::Operation,
    },
    /// List distinct labels on visible issues assigned to this milestone.
    MilestoneLabels {
        milestone: String,
        #[arg(long, default_value_t = 30)]
        page_size: u32,
        #[arg(long)]
        after: Option<String>,
    },
    Artifacts {
        #[command(subcommand)]
        operation: artifacts::Operation,
    },
    /// Manage board-wide labels, issue types, milestones and typed field definitions.
    Metadata {
        #[command(subcommand)]
        operation: catalog::Operation,
    },
    /// Create an issue with a repository number and discussion thread.
    Create {
        channel: String,
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long, value_enum)]
        status: Option<Status>,
        #[command(flatten)]
        properties: Properties,
    },
    /// Make this issue available to workers through the native task queue.
    Enqueue {
        issue: String,
    },
    Pin {
        issue: String,
    },
    Unpin {
        issue: String,
    },
    /// Read by repository issue number or thread ID.
    Get {
        issue: String,
    },
    /// Change supplied fields. Label and assignee lists replace their previous values.
    Update {
        issue: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        status: Option<Status>,
        #[command(flatten)]
        properties: Properties,
        #[arg(long, conflicts_with = "label")]
        clear_labels: bool,
        #[arg(long, conflicts_with = "assignee")]
        clear_assignees: bool,
        #[arg(long, conflicts_with = "milestone")]
        clear_milestone: bool,
        #[arg(long, conflicts_with = "issue_type")]
        clear_type: bool,
        #[arg(long = "clear-field")]
        clear_fields: Vec<String>,
        #[arg(long, conflicts_with = "tenant_type_id")]
        clear_tenant_type: bool,
        #[arg(long = "clear-tenant-field", value_name = "ID")]
        clear_tenant_fields: Vec<String>,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    /// Close as completed, not planned or duplicate.
    Close {
        issue: String,
        #[arg(long, value_enum, default_value = "completed")]
        reason: Reason,
        #[arg(long)]
        duplicate_of: Option<String>,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    Reopen {
        issue: String,
        #[arg(long, value_enum, default_value = "backlog")]
        status: Status,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    List {
        #[arg(long, value_enum, default_value = "open")]
        state: State,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        milestone: Option<String>,
        #[arg(long = "type")]
        issue_type: Option<String>,
        #[arg(long)]
        channel: Option<String>,
        #[command(flatten)]
        page: Page,
    },
    /// Search titles and bodies, or combine qualifiers such as is:open and label:bug.
    Search(Search),
    /// Show a filtered repository board grouped by issue status.
    Board(Search),
    Collaboration {
        #[command(subcommand)]
        operation: collaboration::Operation,
    },
    Relationships {
        #[command(subcommand)]
        operation: relationships::Operation,
    },
}
impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str, key: Option<&str>) -> Result<Option<Value>> {
        let b = board.to_owned();
        let k = key.map(str::to_owned);
        let pin = matches!(&self, Self::Pin { .. });
        let value = match self {
            Self::Delete { issue, if_revision } => serde_json::to_value(
                rpc.delete_issue(api::DeleteIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    if_revision,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Deletion { issue } => serde_json::to_value(
                rpc.get_issue_deletion(api::GetIssueDeletionRequest {
                    board_id: b,
                    issue_id: issue,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::LinkWork {
                issue,
                task,
                kind,
                closes_issue,
                if_revision,
            } => serde_json::to_value(
                rpc.link_issue_work(api::LinkIssueWorkRequest {
                    board_id: b,
                    issue_id: issue,
                    task_id: task,
                    kind,
                    closes_issue,
                    if_revision,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Work { issue } => serde_json::to_value(
                rpc.list_issue_work(api::ListIssueWorkRequest {
                    board_id: b,
                    issue_id: issue,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::PrepareClone {
                issue,
                destination_board,
                channel,
            } => serde_json::to_value(
                rpc.prepare_issue_clone(api::PrepareIssueCloneRequest {
                    board_id: b,
                    issue_id: issue,
                    destination_board_id: destination_board,
                    destination_channel: channel,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Clone { file } => {
                let mut proposal: api::CloneIssueRequest = serde_json::from_reader(
                    std::fs::File::open(&file).with_context(|| format!("opening {}", file.display()))?,
                )?;
                ensure!(proposal.board_id == b, "proposal belongs to a different source board");
                if let Some(key) = k {
                    let mut draft = proposal.draft.into_option().context("missing clone draft")?;
                    ensure!(
                        draft.idempotency_key.as_ref().is_none_or(|existing| existing == &key),
                        "conflicting idempotency key"
                    );
                    draft.idempotency_key = Some(key);
                    proposal.draft = Some(draft).into();
                }
                serde_json::to_value(rpc.clone_issue(proposal).await?.into_owned())?
            }
            Self::Transfer {
                issue,
                destination_board,
                if_revision,
            } => serde_json::to_value(
                rpc.transfer_issue(api::TransferIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    destination_board_id: destination_board,
                    if_revision,
                    idempotency_key: k,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Location { issue } => serde_json::to_value(
                rpc.resolve_issue_location(api::ResolveIssueLocationRequest {
                    board_id: b,
                    issue_id: issue,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Definitions { operation } => operation.run(rpc, board).await?,
            Self::Forms { operation } => operation.run(rpc, board, key).await?,
            Self::Suggestions { operation } => operation.run(rpc, board, key).await?,
            Self::Discover { inbox, search } => {
                let (query, filter, page) = search.parts()?;
                serde_json::to_value(
                    rpc.discover_issues(api::DiscoverIssuesRequest {
                        inbox: api::IssueInboxScope::from(inbox).into(),
                        query,
                        filter: buffa::MessageField::some(filter),
                        page_size: page.page_size,
                        page_token: page.page_token,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Assignees {
                channel,
                principal: Some(principal_id),
                ..
            } => serde_json::to_value(
                rpc.get_issue_assignee(api::GetIssueAssigneeRequest {
                    board_id: b,
                    channel,
                    principal_id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Assignees {
                channel,
                principal: None,
                page_size,
                after,
            } => serde_json::to_value(
                rpc.list_issue_assignees(api::ListIssueAssigneesRequest {
                    board_id: b,
                    channel,
                    page_size,
                    after_principal_id: after,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Assign {
                issue,
                principal,
                enqueue,
                if_revision,
            } => serde_json::to_value(
                rpc.assign_issue(api::AssignIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    principal_id: principal,
                    enqueue,
                    if_revision,
                    idempotency_key: k,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Comments { operation } => Box::pin(operation.run(rpc, board, key)).await?,
            Self::MilestoneLabels {
                milestone,
                page_size,
                after,
            } => serde_json::to_value(
                rpc.list_milestone_labels(api::ListMilestoneLabelsRequest {
                    board_id: b,
                    milestone,
                    page_size,
                    after_label: after,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Pin { issue } | Self::Unpin { issue } => serde_json::to_value(
                rpc.update_issue(api::UpdateIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    patch: Some(api::IssuePatch {
                        pinned: Some(pin),
                        ..Default::default()
                    })
                    .into(),
                    idempotency_key: k,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Metadata { operation } => operation.run(rpc, board).await?,
            Self::Create {
                channel,
                title,
                body,
                status,
                properties: p,
            } => {
                let request = api::CreateIssueRequest {
                    board_id: b,
                    channel,
                    title,
                    body,
                    status: status
                        .map(api::IssueStatus::from)
                        .unwrap_or(api::IssueStatus::Unspecified)
                        .into(),
                    labels: p.label,
                    assignees: p.assignee,
                    issue_type: p.issue_type,
                    milestone: p.milestone,
                    fields: fields(p.fields)?,
                    tenant_type_id: p.tenant_type_id,
                    tenant_fields: fields(p.tenant_fields)?,
                    idempotency_key: k,
                    ..Default::default()
                };
                serde_json::to_value(rpc.create_issue(request).await?.into_owned())?
            }
            Self::Enqueue { issue } => serde_json::to_value(
                rpc.enqueue_issue(api::EnqueueIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    idempotency_key: k,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Get { issue } => serde_json::to_value(
                rpc.get_issue(api::GetIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Update {
                issue,
                title,
                body,
                status,
                properties: p,
                clear_labels,
                clear_assignees,
                clear_milestone,
                clear_type,
                clear_fields,
                clear_tenant_type,
                clear_tenant_fields,
                if_revision,
            } => {
                use api::issue_patch::{MilestoneChange, TypeChange};
                let names = |values: Vec<String>, clear| {
                    (!values.is_empty() || clear)
                        .then_some(api::IssueNames {
                            values,
                            ..Default::default()
                        })
                        .into()
                };
                let patch = api::IssuePatch {
                    title,
                    body,
                    status: status.map(|v| api::IssueStatus::from(v).into()),
                    labels: names(p.label, clear_labels),
                    assignees: names(p.assignee, clear_assignees),
                    milestone_change: p
                        .milestone
                        .map(MilestoneChange::Milestone)
                        .or_else(|| clear_milestone.then(|| MilestoneChange::ClearMilestone(Default::default()))),
                    type_change: p
                        .issue_type
                        .map(TypeChange::IssueType)
                        .or_else(|| clear_type.then(|| TypeChange::ClearIssueType(Default::default()))),
                    fields: fields(p.fields)?,
                    clear_fields,
                    tenant_type_change: p
                        .tenant_type_id
                        .map(api::issue_patch::TenantTypeChange::TenantTypeId)
                        .or_else(|| {
                            clear_tenant_type
                                .then(|| api::issue_patch::TenantTypeChange::ClearTenantType(Default::default()))
                        }),
                    tenant_fields: fields(p.tenant_fields)?,
                    clear_tenant_fields,
                    ..Default::default()
                };
                serde_json::to_value(
                    rpc.update_issue(api::UpdateIssueRequest {
                        board_id: b,
                        issue_id: issue,
                        patch: Some(patch).into(),
                        if_revision,
                        idempotency_key: k,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Close {
                issue,
                reason,
                duplicate_of,
                if_revision,
            } => {
                let reason = match reason {
                    Reason::Completed => api::IssueCloseReason::Completed,
                    Reason::NotPlanned => api::IssueCloseReason::NotPlanned,
                    Reason::Duplicate => api::IssueCloseReason::Duplicate,
                };
                serde_json::to_value(
                    rpc.close_issue(api::CloseIssueRequest {
                        board_id: b,
                        issue_id: issue,
                        reason: reason.into(),
                        duplicate_of,
                        if_revision,
                        idempotency_key: k,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Reopen {
                issue,
                status,
                if_revision,
            } => serde_json::to_value(
                rpc.reopen_issue(api::ReopenIssueRequest {
                    board_id: b,
                    issue_id: issue,
                    status: api::IssueStatus::from(status).into(),
                    if_revision,
                    idempotency_key: k,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::List {
                state,
                label,
                assignee,
                author,
                milestone,
                issue_type,
                channel,
                page,
            } => serde_json::to_value(
                rpc.list_issues(api::ListIssuesRequest {
                    board_id: b,
                    state: Some(state.name().into()),
                    label,
                    assignee,
                    author,
                    milestone,
                    issue_type,
                    channel,
                    page_size: page.page_size,
                    page_token: page.page_token,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Search(search) => {
                let (query, filter, p) = search.parts()?;
                serde_json::to_value(
                    rpc.search_issues(api::SearchIssuesRequest {
                        board_id: b,
                        query,
                        filter: Some(filter).into(),
                        page_size: p.page_size,
                        page_token: p.page_token,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Board(search) => {
                let (query, filter, p) = search.parts()?;
                serde_json::to_value(
                    rpc.get_repository_board(api::GetRepositoryBoardRequest {
                        board_id: b,
                        query,
                        filter: Some(filter).into(),
                        page_size: p.page_size,
                        page_token: p.page_token,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Collaboration { operation } => Box::pin(operation.run(rpc, board, key)).await?,
            Self::Relationships { operation } => Box::pin(operation.run(rpc, board)).await?,
            Self::Artifacts { operation } => return Box::pin(operation.run(rpc, board, key)).await,
        };
        Ok(Some(value))
    }
}
