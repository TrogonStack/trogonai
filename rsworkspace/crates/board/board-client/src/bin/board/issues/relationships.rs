use anyhow::Result;
use board_client::{
    BoardClient,
    trogonai::board::v1alpha1::{self as api, change_issue_relationships_request::Action},
};
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub(crate) enum Operation {
    AddRelated {
        issue: String,
        other: String,
    },
    RemoveRelated {
        issue: String,
        other: String,
    },
    Get {
        issue: String,
    },
    SetParent {
        issue: String,
        parent: String,
        #[arg(long)]
        before: Option<String>,
    },
    RemoveParent {
        issue: String,
    },
    ReorderChild {
        issue: String,
        child: String,
        #[arg(long)]
        before: Option<String>,
    },
    AddBlockedBy {
        issue: String,
        blocker: String,
    },
    RemoveBlockedBy {
        issue: String,
        blocker: String,
    },
    AddBlocks {
        issue: String,
        blocked: String,
    },
    RemoveBlocks {
        issue: String,
        blocked: String,
    },
    MarkDuplicate {
        issue: String,
        canonical: String,
    },
    UnmarkDuplicate {
        issue: String,
    },
}

impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str) -> Result<Value> {
        let (issue, action) = match self {
            Self::AddRelated { issue, other } => (
                issue,
                Action::AddRelated(Box::new(api::RelatedIssue {
                    issue_id: other,
                    ..Default::default()
                })),
            ),
            Self::RemoveRelated { issue, other } => (
                issue,
                Action::RemoveRelated(Box::new(api::RelatedIssue {
                    issue_id: other,
                    ..Default::default()
                })),
            ),
            Self::Get { issue } => {
                let result = rpc
                    .get_issue_relationships(api::GetIssueRelationshipsRequest {
                        board_id: board.into(),
                        issue_id: issue,
                        ..Default::default()
                    })
                    .await?;
                return Ok(serde_json::to_value(result.into_owned())?);
            }
            Self::SetParent { issue, parent, before } => (
                issue,
                Action::SetParent(Box::new(api::SetParent {
                    parent_issue_id: parent,
                    before_issue_id: before,
                    ..Default::default()
                })),
            ),
            Self::RemoveParent { issue } => (issue, Action::RemoveParent(Default::default())),
            Self::ReorderChild { issue, child, before } => (
                issue,
                Action::ReorderChild(Box::new(api::ReorderChild {
                    child_issue_id: child,
                    before_issue_id: before,
                    ..Default::default()
                })),
            ),
            Self::AddBlockedBy { issue, blocker } => (
                issue,
                Action::AddBlockedBy(Box::new(api::BlockedBy {
                    blocker_issue_id: blocker,
                    ..Default::default()
                })),
            ),
            Self::RemoveBlockedBy { issue, blocker } => (
                issue,
                Action::RemoveBlockedBy(Box::new(api::BlockedBy {
                    blocker_issue_id: blocker,
                    ..Default::default()
                })),
            ),
            Self::AddBlocks { issue, blocked } => (
                issue,
                Action::AddBlocks(Box::new(api::BlocksIssue {
                    blocked_issue_id: blocked,
                    ..Default::default()
                })),
            ),
            Self::RemoveBlocks { issue, blocked } => (
                issue,
                Action::RemoveBlocks(Box::new(api::BlocksIssue {
                    blocked_issue_id: blocked,
                    ..Default::default()
                })),
            ),
            Self::MarkDuplicate { issue, canonical } => (
                issue,
                Action::MarkDuplicate(Box::new(api::MarkDuplicate {
                    canonical_issue_id: canonical,
                    ..Default::default()
                })),
            ),
            Self::UnmarkDuplicate { issue } => (issue, Action::UnmarkDuplicate(Default::default())),
        };
        let result = rpc
            .change_issue_relationships(api::ChangeIssueRelationshipsRequest {
                board_id: board.into(),
                issue_id: issue,
                action: Some(action),
                ..Default::default()
            })
            .await?;
        Ok(serde_json::to_value(result.into_owned())?)
    }
}
