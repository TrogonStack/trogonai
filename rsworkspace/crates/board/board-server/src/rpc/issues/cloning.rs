use super::*;
use crate::rpc::issue_relationships::RequestCallers;
use board_runtime::issues::cloning::{CloneAssignments, CloneSource};

impl Gateway {
    pub(in crate::rpc) async fn handle_prepare_issue_clone(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::PrepareIssueCloneRequest>,
    ) -> ServiceResult<api::CloneIssueRequest> {
        let p = input.to_owned_message();
        let destination = p.destination_board_id;
        let channel = p.destination_channel.map(|s| s.parse()).transpose().map_err(invalid)?;
        let (source, data) = Box::pin(self.store.prepare_issue_clone(
            &p.board_id,
            &p.issue_id,
            &destination,
            channel,
            &RequestCallers(self, &ctx),
        ))
        .await
        .map_err(service_error)?;
        let mut assignees = Vec::new();
        for id in data.assignees {
            if self
                .eligible_assignee(&destination, &data.channel, &id)
                .await?
                .is_some()
            {
                assignees.push(id);
            }
        }
        Response::ok(api::CloneIssueRequest {
            board_id: source.board,
            issue_id: source.id,
            source_revision: source.revision,
            draft: Some(api::CreateIssueRequest {
                board_id: destination,
                channel: data.channel.into(),
                title: data.title,
                body: data.body,
                assignees,
                labels: data.labels.into_iter().collect(),
                milestone: data.milestone,
                issue_type: data.issue_type,
                fields: data.fields.into_iter().map(|(id, v)| (id, field_out(v))).collect(),
                tenant_type_id: data.tenant.issue_type,
                tenant_fields: data
                    .tenant
                    .fields
                    .into_iter()
                    .map(|(id, v)| (id, field_out(v)))
                    .collect(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
    }

    pub(in crate::rpc) async fn handle_clone_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CloneIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let source = CloneSource {
            board: p.board_id,
            id: p.issue_id,
            revision: p.source_revision,
        };
        let draft = p
            .draft
            .into_option()
            .ok_or_else(|| invalid("expected editable issue draft"))?;
        let destination = draft.board_id.clone();
        self.caller(&ctx, &destination).await?;
        let token = draft.idempotency_key.clone();
        let key = key(&ctx, token.as_deref())?.ok_or_else(|| invalid("issue cloning needs an idempotency key"))?;
        let default_status = draft.status.as_known() == Some(api::IssueStatus::Unspecified);
        let data = create_data(draft)?;
        let mut candidates = BTreeMap::new();
        for id in &data.assignees {
            if let Some((target, _)) = self.eligible_assignee(&destination, &data.channel, id).await? {
                candidates.insert(id.clone(), target.access);
            }
        }
        let issue = Box::pin(self.store.clone_issue(
            &destination,
            &RequestCallers(self, &ctx),
            source,
            data,
            CloneAssignments {
                default_status,
                candidates,
            },
            key,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(issue_out(issue))
    }
}
