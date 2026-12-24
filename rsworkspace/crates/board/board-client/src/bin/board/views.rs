use anyhow::Result;
use board_client::{BoardClient, trogonai::board::v1alpha1::*};
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub(super) enum Operation {
    List,
    Duplicate {
        source: String,
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        if_revision: u64,
    },
    Pin {
        id: String,
        #[arg(long, default_value = "personal")]
        scope: String,
        #[arg(long)]
        if_revision: u64,
        #[arg(long)]
        unpin: bool,
    },
    Save {
        id: String,
        name: String,
        #[arg(long, default_value = "personal")]
        scope: String,
        #[arg(long, default_value = "board")]
        layout: String,
        #[arg(long, default_value = "")]
        query: String,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        icon: Option<String>,
        /// Limit a personal dashboard view to an inbox.
        #[arg(long, value_enum)]
        inbox: Option<super::issues::Inbox>,
        #[arg(long, help = "Structured IssueFilter as JSON")]
        filter: Option<String>,
        #[arg(long, help = "RepositoryPresentation as JSON")]
        presentation: Option<String>,
        #[arg(long, default_value_t = 0)]
        if_revision: u64,
    },
    Delete {
        id: String,
        #[arg(long, default_value = "personal")]
        scope: String,
        #[arg(long)]
        if_revision: u64,
    },
}

impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str) -> Result<Value> {
        let board_id = board.to_owned();
        Ok(match self {
            Self::List => serde_json::to_value(
                rpc.list_issue_views(ListIssueViewsRequest {
                    board_id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Save {
                id: view_id,
                name,
                description,
                icon,
                scope,
                layout,
                query,
                inbox,
                filter,
                presentation,
                if_revision,
            } => {
                let filter = filter.as_deref().map(serde_json::from_str::<IssueFilter>).transpose()?;
                serde_json::to_value(
                    rpc.save_issue_view(SaveIssueViewRequest {
                        board_id,
                        view_id,
                        name,
                        description,
                        icon,
                        scope,
                        layout,
                        query,
                        inbox: inbox
                            .map(IssueInboxScope::from)
                            .unwrap_or(IssueInboxScope::Unspecified)
                            .into(),
                        if_revision,
                        filter: filter.into(),
                        presentation: presentation
                            .as_deref()
                            .map(serde_json::from_str::<RepositoryPresentation>)
                            .transpose()?
                            .into(),
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Duplicate {
                source,
                id,
                name,
                if_revision,
            } => {
                anyhow::ensure!(board.is_empty(), "duplicate requires --dashboard");
                serde_json::to_value(
                    rpc.duplicate_dashboard_view(DuplicateDashboardViewRequest {
                        source_view_id: source,
                        new_view_id: id,
                        name: name.unwrap_or_default(),
                        if_revision,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?
            }
            Self::Pin {
                id: view_id,
                scope,
                if_revision,
                unpin,
            } => serde_json::to_value(
                rpc.set_issue_view_pin(SetIssueViewPinRequest {
                    board_id,
                    view_id,
                    scope,
                    if_revision,
                    pinned: !unpin,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Delete {
                id: view_id,
                scope,
                if_revision,
            } => serde_json::to_value(
                rpc.delete_issue_view(DeleteIssueViewRequest {
                    board_id,
                    scope,
                    view_id,
                    if_revision,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
        })
    }
}
