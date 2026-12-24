use anyhow::Result;
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub(crate) enum Operation {
    List {
        #[arg(long, default_value_t = 30)]
        page_size: u32,
        #[arg(long)]
        after: Option<String>,
    },
    Get {
        comment: String,
    },
    Edit {
        comment: String,
        markdown: String,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    Delete {
        comment: String,
        #[arg(long)]
        if_revision: Option<u64>,
    },
}
impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str, key: Option<&str>) -> Result<Value> {
        let board_id = board.to_owned();
        let idempotency_key = key.map(str::to_owned);
        Ok(match self {
            Self::List { page_size, after } => serde_json::to_value(
                rpc.list_issue_comments(api::ListIssueCommentsRequest {
                    board_id,
                    page_size,
                    after,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Get { comment } => serde_json::to_value(
                rpc.get_issue_comment(api::GetIssueCommentRequest {
                    board_id,
                    comment_id: comment,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Edit {
                comment,
                markdown,
                if_revision,
            } => serde_json::to_value(
                rpc.update_issue_comment(api::UpdateIssueCommentRequest {
                    board_id,
                    comment_id: comment,
                    if_revision,
                    idempotency_key,
                    content: buffa::MessageField::some(api::Content {
                        markdown,
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Delete { comment, if_revision } => serde_json::to_value(
                rpc.delete_issue_comment(api::DeleteIssueCommentRequest {
                    board_id,
                    comment_id: comment,
                    if_revision,
                    idempotency_key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
        })
    }
}
