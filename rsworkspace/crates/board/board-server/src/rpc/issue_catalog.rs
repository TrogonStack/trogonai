use super::{Gateway, RpcResult, api, invalid, service_error};
use api::issue_metadata::Definition as WireDefinition;
use board_domain::issue_catalog::{CatalogEntry, CatalogKind, Definition, FieldRule};
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

fn from_api(id: String, expected: u64, entry: api::IssueMetadata) -> RpcResult<CatalogEntry> {
    if (!entry.id.is_empty() && entry.id != id) || (entry.revision != 0 && entry.revision != expected) {
        return Err(invalid(
            "send the catalog revision in ifRevision and use the resource ID",
        ));
    }
    let definition = match entry
        .definition
        .ok_or_else(|| invalid("metadata definition is required"))?
    {
        WireDefinition::Label(v) => Definition::Label { color: v.color },
        WireDefinition::IssueType(v) => Definition::IssueType { color: v.color },
        WireDefinition::Milestone(v) => Definition::Milestone {
            closed: v.closed,
            due_on: v.due_on,
        },
        WireDefinition::TextField(v) => Definition::Field(FieldRule::Text {
            max_length: v.max_length,
        }),
        WireDefinition::NumberField(v) => Definition::Field(FieldRule::Number {
            minimum: v.minimum,
            maximum: v.maximum,
        }),
        WireDefinition::DateField(_) => Definition::Field(FieldRule::Date),
        WireDefinition::SingleSelectField(v) => Definition::Field(FieldRule::SingleSelect { options: v.options }),
        WireDefinition::MultiSelectField(v) => Definition::Field(FieldRule::MultiSelect { options: v.options }),
    };
    Ok(CatalogEntry {
        id,
        name: entry.name,
        description: entry.description,
        definition,
        revision: 0,
    })
}
fn to_api(entry: CatalogEntry) -> api::IssueMetadata {
    let definition = match entry.definition {
        Definition::Label { color } => WireDefinition::Label(Box::new(api::MetadataColor {
            color,
            ..Default::default()
        })),
        Definition::IssueType { color } => WireDefinition::IssueType(Box::new(api::MetadataColor {
            color,
            ..Default::default()
        })),
        Definition::Milestone { closed, due_on } => WireDefinition::Milestone(Box::new(api::MetadataMilestone {
            closed,
            due_on,
            ..Default::default()
        })),
        Definition::Field(FieldRule::Text { max_length }) => {
            WireDefinition::TextField(Box::new(api::MetadataTextField {
                max_length,
                ..Default::default()
            }))
        }
        Definition::Field(FieldRule::Number { minimum, maximum }) => {
            WireDefinition::NumberField(Box::new(api::MetadataNumberField {
                minimum,
                maximum,
                ..Default::default()
            }))
        }
        Definition::Field(FieldRule::Date) => WireDefinition::DateField(Default::default()),
        Definition::Field(FieldRule::SingleSelect { options }) => {
            WireDefinition::SingleSelectField(Box::new(api::MetadataSelectField {
                options,
                ..Default::default()
            }))
        }
        Definition::Field(FieldRule::MultiSelect { options }) => {
            WireDefinition::MultiSelectField(Box::new(api::MetadataSelectField {
                options,
                ..Default::default()
            }))
        }
    };
    api::IssueMetadata {
        id: entry.id,
        name: entry.name,
        description: entry.description,
        revision: entry.revision,
        definition: Some(definition),
        ..Default::default()
    }
}
impl Gateway {
    pub(super) async fn handle_list_issue_metadata(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueMetadataRequest>,
    ) -> ServiceResult<api::IssueMetadataList> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let kind = p
            .kind
            .map(|v| match v.as_known() {
                Some(api::MetadataKind::Label) => Ok(CatalogKind::Label),
                Some(api::MetadataKind::IssueType) => Ok(CatalogKind::IssueType),
                Some(api::MetadataKind::Milestone) => Ok(CatalogKind::Milestone),
                Some(api::MetadataKind::Field) => Ok(CatalogKind::Field),
                _ => Err(invalid("unknown catalog kind")),
            })
            .transpose()?;
        let entries = self
            .store
            .list_issue_metadata(&p.board_id, &who, kind)
            .await
            .map_err(service_error)?
            .into_iter()
            .map(to_api)
            .collect();
        Response::ok(api::IssueMetadataList {
            entries,
            ..Default::default()
        })
    }
    pub(super) async fn handle_get_issue_metadata(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueMetadataRequest>,
    ) -> ServiceResult<api::IssueMetadata> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        Response::ok(to_api(
            self.store
                .get_issue_metadata(&p.board_id, &who, &p.id)
                .await
                .map_err(service_error)?,
        ))
    }
    pub(super) async fn handle_save_issue_metadata(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveIssueMetadataRequest>,
    ) -> ServiceResult<api::IssueMetadata> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let entry = from_api(
            p.id.clone(),
            p.if_revision,
            p.entry
                .into_option()
                .ok_or_else(|| invalid("metadata entry is required"))?,
        )?;
        let result = self
            .store
            .change_issue_metadata(&p.board_id, &who, &p.id, p.if_revision, Some(entry))
            .await
            .map_err(service_error)?;
        let saved = result
            .entry
            .ok_or_else(|| ConnectError::new(ErrorCode::Internal, "saved issue metadata is missing"))?;
        Response::ok(to_api(saved))
    }
    pub(super) async fn handle_delete_issue_metadata(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteIssueMetadataRequest>,
    ) -> ServiceResult<api::DeletedIssueMetadata> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let deleted = self
            .store
            .change_issue_metadata(&p.board_id, &who, &p.id, p.if_revision, None)
            .await
            .map_err(service_error)?;
        Response::ok(api::DeletedIssueMetadata {
            id: deleted.id,
            revision: deleted.revision,
            ..Default::default()
        })
    }
}
