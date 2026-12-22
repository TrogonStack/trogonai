use anyhow::Result;
use board_client::{BoardClient, new_tenant_definition_id, new_tenant_option_id, trogonai::board::v1alpha1 as api};
use clap::Subcommand;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum Operation {
    /// Initialize the tenant's starter issue types and fields.
    Initialize,
    List {
        #[arg(long)]
        include_retired: bool,
        #[arg(long)]
        channel: Option<String>,
    },
    /// Create a tenant definition, assigning IDs to the definition and options that omit them.
    Create { file: PathBuf },
    /// Publish a protobuf JSON TenantIssueDefinition. Revision zero creates a new identity.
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
}

fn create_request(mut definition: api::TenantIssueDefinition) -> api::SaveTenantIssueDefinitionRequest {
    use api::{tenant_issue_definition::Definition, tenant_issue_field_definition::Kind};

    if definition.id.is_empty() {
        definition.id = new_tenant_definition_id();
    }
    if let Some(Definition::Field(field)) = &mut definition.definition
        && let Some(Kind::SingleSelect(list) | Kind::MultiSelect(list)) = &mut field.kind
    {
        for option in &mut list.options {
            if option.id.is_empty() {
                option.id = new_tenant_option_id();
            }
        }
    }
    api::SaveTenantIssueDefinitionRequest {
        id: definition.id.clone(),
        definition: buffa::MessageField::some(definition),
        ..Default::default()
    }
}

impl Operation {
    pub(super) async fn run(self, rpc: &BoardClient, board: &str) -> Result<Value> {
        Ok(match self {
            Self::Initialize => serde_json::to_value(
                rpc.initialize_tenant_issue_definitions(api::InitializeTenantIssueDefinitionsRequest::default())
                    .await?
                    .into_owned(),
            )?,
            Self::List {
                include_retired,
                channel,
            } => serde_json::to_value(
                rpc.list_tenant_issue_definitions(api::ListTenantIssueDefinitionsRequest {
                    include_retired,
                    board_id: (!board.is_empty()).then(|| board.to_owned()),
                    channel,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Create { file } => {
                let request = create_request(serde_json::from_reader(std::fs::File::open(file)?)?);
                serde_json::to_value(rpc.save_tenant_issue_definition(request).await?.into_owned())?
            }
            Self::Save { id, file, if_revision } => serde_json::to_value(
                rpc.save_tenant_issue_definition(api::SaveTenantIssueDefinitionRequest {
                    id,
                    if_revision,
                    definition: buffa::MessageField::some(serde_json::from_reader(std::fs::File::open(file)?)?),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Delete { id, if_revision } => serde_json::to_value(
                rpc.delete_tenant_issue_definition(api::DeleteTenantIssueDefinitionRequest {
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

#[cfg(test)]
mod tests;
