use anyhow::Result;
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::{Subcommand, ValueEnum};
use serde_json::Value;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Kind {
    Label,
    IssueType,
    Milestone,
    Field,
}
impl From<Kind> for api::MetadataKind {
    fn from(value: Kind) -> Self {
        match value {
            Kind::Label => Self::Label,
            Kind::IssueType => Self::IssueType,
            Kind::Milestone => Self::Milestone,
            Kind::Field => Self::Field,
        }
    }
}
#[derive(Subcommand)]
pub(crate) enum Spec {
    Label {
        color: String,
    },
    IssueType {
        color: String,
    },
    Milestone {
        #[arg(long)]
        closed: bool,
        #[arg(long)]
        due_on: Option<String>,
    },
    Text {
        #[arg(long)]
        max_length: Option<u32>,
    },
    Number {
        #[arg(long)]
        minimum: Option<f64>,
        #[arg(long)]
        maximum: Option<f64>,
    },
    Date,
    SingleSelect {
        #[arg(required = true)]
        options: Vec<String>,
    },
    MultiSelect {
        #[arg(required = true)]
        options: Vec<String>,
    },
}
impl From<Spec> for api::issue_metadata::Definition {
    fn from(value: Spec) -> Self {
        match value {
            Spec::Label { color } => Self::Label(Box::new(api::MetadataColor {
                color,
                ..Default::default()
            })),
            Spec::IssueType { color } => Self::IssueType(Box::new(api::MetadataColor {
                color,
                ..Default::default()
            })),
            Spec::Milestone { closed, due_on } => Self::Milestone(Box::new(api::MetadataMilestone {
                closed,
                due_on,
                ..Default::default()
            })),
            Spec::Text { max_length } => Self::TextField(Box::new(api::MetadataTextField {
                max_length,
                ..Default::default()
            })),
            Spec::Number { minimum, maximum } => Self::NumberField(Box::new(api::MetadataNumberField {
                minimum,
                maximum,
                ..Default::default()
            })),
            Spec::Date => Self::DateField(Default::default()),
            Spec::SingleSelect { options } => Self::SingleSelectField(Box::new(api::MetadataSelectField {
                options,
                ..Default::default()
            })),
            Spec::MultiSelect { options } => Self::MultiSelectField(Box::new(api::MetadataSelectField {
                options,
                ..Default::default()
            })),
        }
    }
}
#[derive(Subcommand)]
pub(crate) enum Operation {
    List {
        #[arg(long, value_enum)]
        kind: Option<Kind>,
    },
    Get {
        id: String,
    },
    /// Create or replace the definition; name may change while the ID stays stable.
    Save {
        id: String,
        name: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long, default_value_t = 0)]
        if_revision: u64,
        #[command(subcommand)]
        definition: Spec,
    },
    Delete {
        id: String,
        #[arg(long)]
        if_revision: u64,
    },
}
impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str) -> Result<Value> {
        let board_id = board.to_owned();
        Ok(match self {
            Self::List { kind } => serde_json::to_value(
                rpc.list_issue_metadata(api::ListIssueMetadataRequest {
                    board_id,
                    kind: kind.map(|k| api::MetadataKind::from(k).into()),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Get { id } => serde_json::to_value(
                rpc.get_issue_metadata(api::GetIssueMetadataRequest {
                    board_id,
                    id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Save {
                id,
                name,
                description,
                if_revision,
                definition,
            } => serde_json::to_value(
                rpc.save_issue_metadata(api::SaveIssueMetadataRequest {
                    board_id,
                    id,
                    if_revision,
                    entry: buffa::MessageField::some(api::IssueMetadata {
                        name,
                        description,
                        definition: Some(definition.into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Delete { id, if_revision } => serde_json::to_value(
                rpc.delete_issue_metadata(api::DeleteIssueMetadataRequest {
                    board_id,
                    id,
                    if_revision,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
        })
    }
}
