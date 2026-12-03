use super::{Gateway, RpcResult, api, invalid, service_error};
use board_domain::tenant_definitions::{Definition, DefinitionKind, FieldKind, OptionDefinition, Visibility};
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

fn options_in(options: Vec<api::TenantSelectOption>) -> Vec<OptionDefinition> {
    options
        .into_iter()
        .map(|o| OptionDefinition {
            id: o.id,
            name: o.name,
            description: o.description,
            color: o.color,
            retired: o.retired,
        })
        .collect()
}
pub(super) fn options_out(options: Vec<OptionDefinition>) -> api::TenantSelectOptions {
    api::TenantSelectOptions {
        options: options
            .into_iter()
            .map(|o| api::TenantSelectOption {
                id: o.id,
                name: o.name,
                description: o.description,
                color: o.color,
                retired: o.retired,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn decode(input: api::TenantIssueDefinition, id: String, revision: u64) -> RpcResult<Definition> {
    use api::{tenant_issue_definition::Definition as D, tenant_issue_field_definition::Kind as F};
    if (!input.id.is_empty() && input.id != id) || (input.revision != 0 && input.revision != revision) {
        return Err(invalid("definition identity or revision differs from request"));
    }
    let kind = match input.definition.ok_or_else(|| invalid("missing tenant definition"))? {
        D::IssueType(t) => DefinitionKind::IssueType { color: t.color },
        D::Field(f) => {
            let visibility = match f.visibility.as_str() {
                "" | "restricted" => Visibility::Restricted,
                "public" => Visibility::Public,
                _ => return Err(invalid("invalid field visibility")),
            };
            let kind = match f.kind.ok_or_else(|| invalid("missing field kind"))? {
                F::Text(_) => FieldKind::Text,
                F::Number(_) => FieldKind::Number,
                F::Date(_) => FieldKind::Date,
                F::SingleSelect(list) => FieldKind::SingleSelect(options_in(list.options)),
                F::MultiSelect(list) => FieldKind::MultiSelect(options_in(list.options)),
            };
            DefinitionKind::Field {
                kind,
                visibility,
                pinned_types: f.pinned_type_ids.into_iter().collect(),
                pin_untyped: f.pin_untyped,
            }
        }
    };
    Ok(Definition {
        id,
        name: input.name,
        description: input.description,
        retired: input.retired,
        revision,
        kind,
    })
}

fn wire(d: Definition) -> api::TenantIssueDefinition {
    use api::{tenant_issue_definition::Definition as D, tenant_issue_field_definition::Kind as F};
    let definition = match d.kind {
        DefinitionKind::IssueType { color } => D::IssueType(Box::new(api::MetadataColor {
            color,
            ..Default::default()
        })),
        DefinitionKind::Field {
            kind,
            visibility,
            pinned_types,
            pin_untyped,
        } => {
            let kind = match kind {
                FieldKind::Text => F::Text(Default::default()),
                FieldKind::Number => F::Number(Default::default()),
                FieldKind::Date => F::Date(Default::default()),
                FieldKind::SingleSelect(opts) => F::SingleSelect(Box::new(options_out(opts))),
                FieldKind::MultiSelect(opts) => F::MultiSelect(Box::new(options_out(opts))),
            };
            D::Field(Box::new(api::TenantIssueFieldDefinition {
                visibility: match visibility {
                    Visibility::Restricted => "restricted",
                    Visibility::Public => "public",
                }
                .into(),
                pinned_type_ids: pinned_types.into_iter().collect(),
                pin_untyped,
                kind: Some(kind),
                ..Default::default()
            }))
        }
    };
    api::TenantIssueDefinition {
        id: d.id,
        name: d.name,
        description: d.description,
        retired: d.retired,
        revision: d.revision,
        definition: Some(definition),
        ..Default::default()
    }
}

impl Gateway {
    pub(super) async fn handle_initialize_tenant_issue_definitions(
        &self,
        ctx: RequestContext,
        _: ServiceRequest<'_, api::InitializeTenantIssueDefinitionsRequest>,
    ) -> ServiceResult<api::TenantIssueDefinitions> {
        let caller = self.caller(&ctx, "").await?;
        let entries = self
            .store
            .initialize_tenant_issue_definitions(&caller)
            .await
            .map_err(service_error)?;
        Response::ok(api::TenantIssueDefinitions {
            entries: entries.into_iter().map(wire).collect(),
            ..Default::default()
        })
    }

    pub(super) async fn handle_list_tenant_issue_definitions(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListTenantIssueDefinitionsRequest>,
    ) -> ServiceResult<api::TenantIssueDefinitions> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, p.board_id.as_deref().unwrap_or("")).await?;
        if let Some(board) = &p.board_id {
            let grants = self.store.board_state(board).await.map_err(service_error)?;
            let decision = match p.channel {
                Some(channel) => grants.resolve(&caller.access, &channel.parse().map_err(invalid)?),
                None => grants.resolve_board(&caller.access),
            };
            if !decision.permissions.contains(&board_domain::board::Permission::Read) {
                return Err(super::denied());
            }
        } else if p.channel.is_some() {
            return Err(invalid("channel requires a board"));
        }
        let entries = self
            .store
            .list_tenant_issue_definitions(&caller, p.include_retired)
            .await
            .map_err(service_error)?
            .into_iter()
            .map(wire)
            .collect();
        Response::ok(api::TenantIssueDefinitions {
            entries,
            ..Default::default()
        })
    }
    pub(super) async fn handle_save_tenant_issue_definition(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveTenantIssueDefinitionRequest>,
    ) -> ServiceResult<api::TenantIssueDefinition> {
        let caller = self.caller(&ctx, "").await?;
        let p = input.to_owned_message();
        let definition = decode(
            p.definition
                .into_option()
                .ok_or_else(|| invalid("missing tenant definition"))?,
            p.id.clone(),
            p.if_revision,
        )?;
        let saved = self
            .store
            .change_tenant_issue_definition(&caller, &p.id, p.if_revision, Some(definition))
            .await
            .map_err(service_error)?;
        let definition = saved
            .definition
            .ok_or_else(|| ConnectError::new(ErrorCode::Internal, "saved tenant definition is missing"))?;
        Response::ok(wire(definition))
    }
    pub(super) async fn handle_delete_tenant_issue_definition(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteTenantIssueDefinitionRequest>,
    ) -> ServiceResult<api::DeletedIssueMetadata> {
        let caller = self.caller(&ctx, "").await?;
        let p = input.to_owned_message();
        let saved = self
            .store
            .change_tenant_issue_definition(&caller, &p.id, p.if_revision, None)
            .await
            .map_err(service_error)?;
        Response::ok(api::DeletedIssueMetadata {
            id: saved.id,
            revision: saved.revision,
            ..Default::default()
        })
    }
}
