use anyhow::{Context, Result};
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::Subcommand;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Operation {
    List,
    Get {
        id: String,
    },
    /// Publish a protobuf JSON IssueFormDefinition. Revision zero creates a new form.
    Save {
        id: String,
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        if_revision: u64,
    },
    Delete {
        id: String,
        #[arg(long)]
        if_revision: u64,
    },
    /// Submit a JSON object mapping question IDs to typed answers.
    Submit {
        id: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        answers: Option<PathBuf>,
    },
}
fn read_json<T: DeserializeOwned>(path: &PathBuf) -> Result<T> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(serde_json::from_reader(file)?)
}
impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str, key: Option<&str>) -> Result<Value> {
        let board_id = board.to_owned();
        Ok(match self {
            Self::List => serde_json::to_value(
                rpc.list_issue_forms(api::ListIssueFormsRequest {
                    board_id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Get { id } => serde_json::to_value(
                rpc.get_issue_form(api::GetIssueFormRequest {
                    board_id,
                    id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Save { id, file, if_revision } => serde_json::to_value(
                rpc.save_issue_form(api::SaveIssueFormRequest {
                    board_id,
                    id,
                    if_revision,
                    form: buffa::MessageField::some(read_json(&file)?),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Delete { id, if_revision } => serde_json::to_value(
                rpc.delete_issue_form(api::DeleteIssueFormRequest {
                    board_id,
                    id,
                    if_revision,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Submit {
                id,
                revision,
                title,
                answers,
            } => serde_json::to_value(
                rpc.submit_issue_form(api::SubmitIssueFormRequest {
                    board_id,
                    id,
                    form_revision: revision,
                    title,
                    answers: answers.as_ref().map(read_json).transpose()?.unwrap_or_default(),
                    idempotency_key: key.map(str::to_owned),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
        })
    }
}
