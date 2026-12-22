use anyhow::{Context, Result, ensure};
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::{Subcommand, ValueEnum};
use serde_json::Value;
use std::{io::Read, path::PathBuf};
#[path = "artifact_download.rs"]
mod download;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Kind {
    Generic,
    Link,
    Plan,
    EmbeddedHtml,
}
impl From<Kind> for api::IssueArtifactKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Generic => Self::Generic,
            Kind::Link => Self::Link,
            Kind::Plan => Self::Plan,
            Kind::EmbeddedHtml => Self::EmbeddedHtml,
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum Operation {
    /// Export artifact files or write one artifact to stdout.
    Download(download::Download),
    Move {
        issue: String,
        number: u64,
        #[arg(long)]
        before: Option<u64>,
        #[arg(long)]
        if_order: String,
    },
    History {
        issue: String,
        number: u64,
        #[arg(long, default_value_t = 0)]
        after: u64,
        #[arg(long, default_value_t = 30)]
        limit: u32,
    },
    Version {
        issue: String,
        number: u64,
        revision: u64,
    },
    Restore {
        issue: String,
        number: u64,
        revision: u64,
        #[arg(long)]
        if_revision: u64,
    },
    List {
        issue: String,
        #[arg(long)]
        manual: bool,
        #[arg(long, requires = "manual")]
        if_order: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: u32,
        #[arg(long, default_value_t = 0)]
        after: u64,
    },
    Get {
        issue: String,
        number: u64,
    },
    Create {
        issue: String,
        name: String,
        #[arg(default_value = "")]
        body: String,
        /// Embed a local image or video in a Markdown note or plan. Repeat for more files.
        #[arg(long = "attach")]
        attachments: Vec<PathBuf>,
        #[arg(long, value_enum, default_value = "generic")]
        kind: Kind,
    },
    Update {
        issue: String,
        number: u64,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long = "attach")]
        attachments: Vec<PathBuf>,
        #[arg(long)]
        if_revision: Option<u64>,
    },
    Delete {
        issue: String,
        number: u64,
        #[arg(long)]
        if_revision: Option<u64>,
    },
}
impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str, key: Option<&str>) -> Result<Option<Value>> {
        let key = key.map(str::to_owned);
        let board_id = board.to_owned();
        Ok(Some(match self {
            Self::Download(download) => return download.run(rpc, board).await,
            Self::Move {
                issue: issue_id,
                number: artifact_number,
                before: before_number,
                if_order,
            } => serde_json::to_value(
                rpc.move_issue_artifact(api::MoveIssueArtifactRequest {
                    board_id,
                    issue_id,
                    artifact_number,
                    before_number,
                    if_order,
                    idempotency_key: key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::History {
                issue: issue_id,
                number: artifact_number,
                after: after_revision,
                limit: page_size,
            } => serde_json::to_value(
                rpc.list_artifact_versions(api::ListArtifactVersionsRequest {
                    board_id,
                    issue_id,
                    artifact_number,
                    after_revision,
                    page_size,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Version {
                issue: issue_id,
                number: artifact_number,
                revision,
            } => serde_json::to_value(
                rpc.get_artifact_version(api::GetArtifactVersionRequest {
                    board_id,
                    issue_id,
                    artifact_number,
                    revision,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Restore {
                issue: issue_id,
                number: artifact_number,
                revision,
                if_revision,
            } => serde_json::to_value(
                rpc.restore_artifact_version(api::RestoreArtifactVersionRequest {
                    board_id,
                    issue_id,
                    artifact_number,
                    revision,
                    if_revision,
                    idempotency_key: key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::List {
                issue,
                manual,
                if_order,
                limit,
                after,
            } => serde_json::to_value(
                rpc.list_issue_artifacts(api::ListIssueArtifactsRequest {
                    board_id,
                    issue_id: issue,
                    page_size: limit,
                    after_number: after,
                    order: manual.then(|| "manual".into()),
                    if_order,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Get { issue, number } => serde_json::to_value(
                rpc.get_issue_artifact(api::GetIssueArtifactRequest {
                    board_id,
                    issue_id: issue,
                    artifact_number: number,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Create {
                issue,
                name,
                body,
                kind,
                attachments,
            } => serde_json::to_value(
                rpc.create_issue_artifact(api::CreateIssueArtifactRequest {
                    attachments: uploads(&attachments)?,
                    board_id,
                    issue_id: issue,
                    kind: api::IssueArtifactKind::from(kind).into(),
                    name,
                    body,
                    idempotency_key: key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Update {
                issue,
                number,
                name,
                body,
                if_revision,
                attachments,
            } => serde_json::to_value(
                rpc.update_issue_artifact(api::UpdateIssueArtifactRequest {
                    attachments: uploads(&attachments)?,
                    board_id,
                    issue_id: issue,
                    artifact_number: number,
                    name,
                    body,
                    if_revision,
                    idempotency_key: key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Delete {
                issue,
                number,
                if_revision,
            } => serde_json::to_value(
                rpc.delete_issue_artifact(api::DeleteIssueArtifactRequest {
                    board_id,
                    issue_id: issue,
                    artifact_number: number,
                    if_revision,
                    idempotency_key: key,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
        }))
    }
}

fn uploads(paths: &[PathBuf]) -> Result<Vec<api::IssueFormUpload>> {
    ensure!(paths.len() <= 8, "choose at most eight files");
    let mut total = 0;
    let mut files = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("attachment needs a UTF-8 filename")?
            .to_owned();
        let mut content = Vec::new();
        std::fs::File::open(path)?
            .take(256 * 1024 + 1)
            .read_to_end(&mut content)?;
        ensure!(content.len() <= 256 * 1024, "file exceeds 256 KiB");
        total += content.len();
        ensure!(total <= 512 * 1024, "files exceed 512 KiB combined");
        files.push(api::IssueFormUpload {
            name,
            content,
            ..Default::default()
        });
    }
    Ok(files)
}
