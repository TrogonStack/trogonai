use anyhow::Result;
use api::change_issue_collaboration_request::Action;
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub(crate) enum Operation {
    Get {
        issue: String,
    },
    Lock {
        issue: String,
        #[arg(long,value_parser=["off-topic","too heated","resolved","spam"])]
        reason: Option<String>,
    },
    Unlock {
        issue: String,
    },
    Pin {
        issue: String,
        message: String,
    },
    Unpin {
        issue: String,
        message: String,
    },
    React {
        issue: String,
        message: String,
        #[arg(allow_hyphen_values = true)]
        reaction: String,
    },
    Unreact {
        issue: String,
        message: String,
        #[arg(allow_hyphen_values = true)]
        reaction: String,
    },
    Subscribe {
        issue: String,
    },
    Unsubscribe {
        issue: String,
    },
    Notifications {
        issue: String,
        #[arg(long)]
        after: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: u32,
    },
}
impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str, key: Option<&str>) -> Result<Value> {
        let subscribed = matches!(self, Self::Subscribe { .. });
        let (issue, action) = match self {
            Self::Get { issue } => {
                return Ok(serde_json::to_value(
                    rpc.get_issue_collaboration(api::GetIssueRequest {
                        board_id: board.into(),
                        issue_id: issue,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?);
            }
            Self::Subscribe { issue } | Self::Unsubscribe { issue } => {
                return Ok(serde_json::to_value(
                    rpc.set_issue_subscription(api::SetIssueSubscriptionRequest {
                        board_id: board.into(),
                        issue_id: issue,
                        subscribed,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?);
            }
            Self::Notifications { issue, after, limit } => {
                return Ok(serde_json::to_value(
                    rpc.read_issue_notifications(api::ReadIssueNotificationsRequest {
                        board_id: board.into(),
                        issue_id: issue,
                        after,
                        limit,
                        ..Default::default()
                    })
                    .await?
                    .into_owned(),
                )?);
            }
            Self::Lock { issue, reason } => (
                issue,
                Action::Lock(Box::new(api::LockConversation {
                    reason,
                    ..Default::default()
                })),
            ),
            Self::Unlock { issue } => (issue, Action::Unlock(Default::default())),
            Self::Pin { issue, message } => (issue, Action::PinMessageId(message)),
            Self::Unpin { issue, message } => (issue, Action::UnpinMessageId(message)),
            Self::React {
                issue,
                message,
                reaction,
            } => (
                issue,
                Action::AddReaction(Box::new(api::IssueReaction {
                    message_id: message,
                    content: reaction,
                    ..Default::default()
                })),
            ),
            Self::Unreact {
                issue,
                message,
                reaction,
            } => (
                issue,
                Action::RemoveReaction(Box::new(api::IssueReaction {
                    message_id: message,
                    content: reaction,
                    ..Default::default()
                })),
            ),
        };
        Ok(serde_json::to_value(
            rpc.change_issue_collaboration(api::ChangeIssueCollaborationRequest {
                board_id: board.into(),
                issue_id: issue,
                idempotency_key: key.map(str::to_owned),
                action: Some(action),
                ..Default::default()
            })
            .await?
            .into_owned(),
        )?)
    }
}
