use anyhow::Result;
use api::suggestion_action::Change;
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::Subcommand;
use serde_json::Value;

#[derive(Subcommand)]
pub(crate) enum Operation {
    List {
        issue: String,
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        action: Option<String>,
    },
    Propose {
        issue: String,
        #[command(subcommand)]
        action: Action,
        #[arg(long)]
        rationale: Option<String>,
        #[arg(long, value_parser=["LOW","MEDIUM","HIGH"])]
        confidence: Option<String>,
    },
    Approve {
        issue: String,
        id: String,
    },
    Dismiss {
        issue: String,
        id: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum Action {
    SetType {
        name: String,
    },
    AddLabel {
        label: String,
    },
    /// Supply a protobuf JSON IssueField, such as '{"number":3}'.
    AddField {
        name: String,
        value: String,
    },
    AddAssignee {
        id: String,
    },
    CloseIssue {
        #[arg(value_parser=["completed","not_planned"])]
        reason: String,
    },
    CloseAsDuplicate {
        canonical: String,
    },
}
impl Action {
    fn wire(self) -> Result<api::SuggestionAction> {
        Ok(api::SuggestionAction {
            change: Some(match self {
                Self::SetType { name } => Change::SetType(name),
                Self::AddLabel { label } => Change::AddLabel(label),
                Self::AddField { name, value } => Change::AddField(Box::new(api::SuggestedField {
                    name,
                    value: buffa::MessageField::some(serde_json::from_str(&value)?),
                    ..Default::default()
                })),
                Self::AddAssignee { id } => Change::AddAssignee(id),
                Self::CloseIssue { reason } => Change::CloseIssue(reason),
                Self::CloseAsDuplicate { canonical } => Change::CloseAsDuplicateOfIssueId(canonical),
            }),
            ..Default::default()
        })
    }
}

impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str, key: Option<&str>) -> Result<Value> {
        let board_id = board.to_owned();
        let idempotency_key = key.map(str::to_owned);
        let review = |issue_id, id| api::ReviewIssueSuggestionRequest {
            board_id: board.to_owned(),
            issue_id,
            id,
            idempotency_key: key.map(str::to_owned),
            ..Default::default()
        };
        Ok(match self {
            Self::List { issue, state, action } => serde_json::to_value(
                rpc.list_issue_suggestions(api::ListIssueSuggestionsRequest {
                    board_id,
                    issue_id: issue,
                    state,
                    action,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Propose {
                issue,
                action,
                rationale,
                confidence,
            } => serde_json::to_value(
                rpc.propose_issue_suggestion(api::ProposeIssueSuggestionRequest {
                    board_id,
                    issue_id: issue,
                    action: buffa::MessageField::some(action.wire()?),
                    rationale,
                    confidence,
                    idempotency_key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Approve { issue, id } => {
                serde_json::to_value(rpc.approve_issue_suggestion(review(issue, id)).await?.into_owned())?
            }
            Self::Dismiss { issue, id } => {
                serde_json::to_value(rpc.dismiss_issue_suggestion(review(issue, id)).await?.into_owned())?
            }
        })
    }
}
