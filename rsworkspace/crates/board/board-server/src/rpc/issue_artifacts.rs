use super::{Gateway, RpcResult, api, invalid, issues::key, service_error};
use api::IssueArtifactKind as Wire;
use board_domain::artifact::{
    Artifact, ArtifactKind, ArtifactOutcome, ArtifactOutcomeCase, ArtifactPatch, ArtifactRequest, NewArtifact,
};
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

fn output(a: Artifact) -> api::IssueArtifact {
    let content = a.content.into_option().unwrap_or_default();
    let kind = match content.kind {
        ArtifactKind::ARTIFACT_KIND_UNSPECIFIED => api::IssueArtifactKind::Unspecified,
        ArtifactKind::Generic => api::IssueArtifactKind::Generic,
        ArtifactKind::Link => api::IssueArtifactKind::Link,
        ArtifactKind::Plan => api::IssueArtifactKind::Plan,
        ArtifactKind::EmbeddedHtml => api::IssueArtifactKind::EmbeddedHtml,
    };
    api::IssueArtifact {
        attachments: a
            .media
            .into_iter()
            .map(|m| api::ArtifactMedia {
                id: m.id,
                name: m.name,
                content_type: m.content_type,
                size: m.size,
                ..Default::default()
            })
            .collect(),
        id: a.id,
        number: a.number,
        issue_id: a.issue_id,
        revision: a.revision,
        kind: kind.into(),
        name: content.name,
        body: content.body,
        creator: a.creator,
        updated_by: a.updated_by,
        created_at_ms: a.created_at_ms,
        updated_at_ms: a.updated_at_ms,
        ..Default::default()
    }
}
fn with_uploads(request: ArtifactRequest, files: Vec<api::IssueFormUpload>) -> ArtifactRequest {
    if files.is_empty() {
        return request;
    }
    let uploads = files
        .into_iter()
        .map(|f| board_domain::issue_form::Upload {
            name: f.name,
            content: f.content,
        })
        .collect();
    ArtifactRequest::WithMedia {
        request: Box::new(request),
        change: board_domain::artifact::media::MediaChange::Attach(uploads),
    }
}
fn saved(outcome: ArtifactOutcome) -> RpcResult<api::IssueArtifact> {
    let Some(ArtifactOutcomeCase::Saved(artifact)) = outcome.outcome else {
        return Err(ConnectError::new(
            ErrorCode::Internal,
            "artifact write returned an unexpected result",
        ));
    };
    Ok(output(*artifact))
}

impl Gateway {
    pub(super) async fn handle_complete_task_with_artifacts(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CompleteTaskWithArtifactsRequest>,
    ) -> ServiceResult<api::TaskArtifactReceipt> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let outputs = p
            .outputs
            .into_iter()
            .map(|f| {
                let kind = match f.kind.as_known() {
                    Some(api::IssueArtifactKind::Generic | api::IssueArtifactKind::Unspecified) => {
                        ArtifactKind::Generic
                    }
                    Some(api::IssueArtifactKind::Plan) => ArtifactKind::Plan,
                    Some(api::IssueArtifactKind::EmbeddedHtml) => ArtifactKind::EmbeddedHtml,
                    _ => return Err(invalid("unsupported task output kind")),
                };
                Ok(NewArtifact {
                    kind,
                    name: f.name,
                    body: f.body,
                })
            })
            .collect::<RpcResult<Vec<_>>>()?;
        let numbers = Box::pin(self.store.complete_task_with_artifacts(
            &p.board_id,
            &caller,
            &p.issue_id,
            &p.task_id,
            p.epoch,
            outputs,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(api::TaskArtifactReceipt {
            artifact_numbers: numbers,
            ..Default::default()
        })
    }
    pub(super) async fn handle_get_artifact_media(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetArtifactMediaRequest>,
    ) -> ServiceResult<api::IssueFormUpload> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let file = Box::pin(self.store.artifact_media(
            &p.board_id,
            &caller,
            &p.issue_id,
            p.artifact_number,
            p.revision,
            &p.media_id,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(api::IssueFormUpload {
            name: file.name,
            content: file.content,
            ..Default::default()
        })
    }
    pub(super) async fn handle_move_issue_artifact(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::MoveIssueArtifactRequest>,
    ) -> ServiceResult<api::MovedIssueArtifact> {
        let p = input.to_owned_message();
        let request = ArtifactRequest::Move {
            number: p.artifact_number,
            before: p.before_number,
            expected_order: p.if_order,
        };
        let outcome =
            Box::pin(self.artifact_write(&ctx, &p.board_id, &p.issue_id, request, p.idempotency_key.as_deref()))
                .await?;
        let Some(ArtifactOutcomeCase::Moved(moved)) = outcome.outcome.as_ref() else {
            return Err(ConnectError::new(
                ErrorCode::Internal,
                "unexpected artifact move result",
            ));
        };
        Response::ok(api::MovedIssueArtifact {
            artifact_number: moved.number,
            order_token: moved.order_token.clone(),
            ..Default::default()
        })
    }
    pub(super) async fn handle_list_artifact_versions(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListArtifactVersionsRequest>,
    ) -> ServiceResult<api::ArtifactVersionPage> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let limit = if p.page_size == 0 { 30 } else { p.page_size as usize };
        let (items, next) = Box::pin(self.store.artifact_versions(
            &p.board_id,
            &caller,
            &p.issue_id,
            p.artifact_number,
            p.after_revision,
            limit,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(api::ArtifactVersionPage {
            versions: items
                .into_iter()
                .map(|v| {
                    let content = v.content.into_option().unwrap_or_default();
                    api::ArtifactVersionSummary {
                        revision: v.revision,
                        name: content.name,
                        author: v.updated_by,
                        updated_at_ms: v.updated_at_ms,
                        ..Default::default()
                    }
                })
                .collect(),
            next_after_revision: next,
            ..Default::default()
        })
    }
    pub(super) async fn handle_get_artifact_version(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetArtifactVersionRequest>,
    ) -> ServiceResult<api::IssueArtifact> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let version =
            Box::pin(
                self.store
                    .artifact_version(&p.board_id, &caller, &p.issue_id, p.artifact_number, p.revision),
            )
            .await
            .map_err(service_error)?;
        Response::ok(output(version))
    }
    pub(super) async fn handle_restore_artifact_version(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::RestoreArtifactVersionRequest>,
    ) -> ServiceResult<api::IssueArtifact> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let v = Box::pin(
            self.store
                .artifact_version(&p.board_id, &caller, &p.issue_id, p.artifact_number, p.revision),
        )
        .await
        .map_err(service_error)?;
        let content = v.content.into_option().unwrap_or_default();
        let mut request = ArtifactRequest::Update {
            number: p.artifact_number,
            expected: Some(p.if_revision),
            patch: ArtifactPatch {
                name: Some(content.name),
                body: Some(content.body),
            },
        };
        let restore_media = if v.media.is_empty() {
            match Box::pin(self.store.artifact_version(
                &p.board_id,
                &caller,
                &v.issue_id,
                p.artifact_number,
                p.if_revision,
            ))
            .await
            {
                Ok(previous) => !previous.media.is_empty(),
                Err(error) if error.downcast_ref() == Some(&board_domain::artifact::ArtifactError::Missing) => false,
                Err(error) => return Err(service_error(error)),
            }
        } else {
            true
        };
        if restore_media {
            request = ArtifactRequest::WithMedia {
                request: Box::new(request),
                change: board_domain::artifact::media::MediaChange::Restore(v.media),
            };
        }
        Response::ok(saved(
            Box::pin(self.artifact_write(&ctx, &p.board_id, &v.issue_id, request, p.idempotency_key.as_deref()))
                .await?,
        )?)
    }
    async fn artifact_write(
        &self,
        ctx: &RequestContext,
        board: &str,
        issue: &str,
        request: ArtifactRequest,
        body_key: Option<&str>,
    ) -> RpcResult<ArtifactOutcome> {
        let caller = self.caller(ctx, board).await?;
        self.store
            .mutate_issue_artifact(board, &caller, issue, request, key(ctx, body_key)?)
            .await
            .map_err(service_error)
    }
    pub(super) async fn handle_create_issue_artifact(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CreateIssueArtifactRequest>,
    ) -> ServiceResult<api::IssueArtifact> {
        let p = input.to_owned_message();
        let kind = match p.kind.as_known() {
            Some(Wire::Generic | Wire::Unspecified) => ArtifactKind::Generic,
            Some(Wire::Link) => ArtifactKind::Link,
            Some(Wire::Plan) => ArtifactKind::Plan,
            Some(Wire::EmbeddedHtml) => ArtifactKind::EmbeddedHtml,
            None => return Err(invalid("unknown artifact kind")),
        };
        let result = self
            .artifact_write(
                &ctx,
                &p.board_id,
                &p.issue_id,
                with_uploads(
                    ArtifactRequest::Create(NewArtifact {
                        kind,
                        name: p.name,
                        body: p.body,
                    }),
                    p.attachments,
                ),
                p.idempotency_key.as_deref(),
            )
            .await?;
        Response::ok(saved(result)?)
    }
    pub(super) async fn handle_update_issue_artifact(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::UpdateIssueArtifactRequest>,
    ) -> ServiceResult<api::IssueArtifact> {
        let p = input.to_owned_message();
        let result = self
            .artifact_write(
                &ctx,
                &p.board_id,
                &p.issue_id,
                with_uploads(
                    ArtifactRequest::Update {
                        number: p.artifact_number,
                        expected: p.if_revision,
                        patch: ArtifactPatch {
                            name: p.name,
                            body: p.body,
                        },
                    },
                    p.attachments,
                ),
                p.idempotency_key.as_deref(),
            )
            .await?;
        Response::ok(saved(result)?)
    }
    pub(super) async fn handle_delete_issue_artifact(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteIssueArtifactRequest>,
    ) -> ServiceResult<api::DeletedIssueArtifact> {
        let p = input.to_owned_message();
        let result = self
            .artifact_write(
                &ctx,
                &p.board_id,
                &p.issue_id,
                ArtifactRequest::Delete {
                    number: p.artifact_number,
                    expected: p.if_revision,
                },
                p.idempotency_key.as_deref(),
            )
            .await?;
        let Some(ArtifactOutcomeCase::Deleted(deleted)) = result.outcome.as_ref() else {
            return Err(ConnectError::new(
                ErrorCode::Internal,
                "artifact delete returned an unexpected result",
            ));
        };
        Response::ok(api::DeletedIssueArtifact {
            number: deleted.number,
            revision: deleted.revision,
            ..Default::default()
        })
    }
    pub(super) async fn handle_get_issue_artifact(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueArtifactRequest>,
    ) -> ServiceResult<api::IssueArtifact> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let result = self
            .store
            .get_issue_artifact(&p.board_id, &caller, &p.issue_id, p.artifact_number)
            .await
            .map_err(service_error)?;
        Response::ok(output(result))
    }
    pub(super) async fn handle_list_issue_artifacts(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueArtifactsRequest>,
    ) -> ServiceResult<api::IssueArtifactPage> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let limit = if p.page_size == 0 { 30 } else { p.page_size as usize };
        if p.order.as_deref() == Some("manual") {
            let (items, next, token) = Box::pin(self.store.ordered_issue_artifacts(
                &p.board_id,
                &caller,
                &p.issue_id,
                p.after_number,
                limit,
                p.if_order.as_deref(),
            ))
            .await
            .map_err(service_error)?;
            return Response::ok(api::IssueArtifactPage {
                artifacts: items.into_iter().map(output).collect(),
                next_after_number: next,
                order_token: Some(token),
                ..Default::default()
            });
        }
        if p.order.as_deref().is_some_and(|order| order != "number") || p.if_order.is_some() {
            return Err(invalid("invalid artifact ordering"));
        }
        let (items, next) = self
            .store
            .list_issue_artifacts(&p.board_id, &caller, &p.issue_id, p.after_number, limit)
            .await
            .map_err(service_error)?;
        Response::ok(api::IssueArtifactPage {
            artifacts: items.into_iter().map(output).collect(),
            next_after_number: next,
            ..Default::default()
        })
    }
}
