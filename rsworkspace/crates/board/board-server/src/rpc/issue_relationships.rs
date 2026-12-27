use super::{api, invalid, service_error};
use crate::Gateway;
use api::change_issue_relationships_request::Action;
use board_domain::issue_relationships::{IssueRelationships, RelationshipAction, RelationshipError};
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

pub(super) struct RequestCallers<'a>(pub(super) &'a Gateway, pub(super) &'a RequestContext);

impl board_runtime::issue_relationships::BoardCallers for RequestCallers<'_> {
    async fn caller(&self, board: &str) -> anyhow::Result<Option<board_runtime::access::Caller>> {
        match self.0.caller(self.1, board).await {
            Ok(caller) => Ok(Some(caller)),
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::PermissionDenied | ErrorCode::Unauthenticated | ErrorCode::NotFound
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
}

fn relation_error(error: anyhow::Error) -> ConnectError {
    for cause in error.chain() {
        if let Some(e) = cause.downcast_ref::<RelationshipError>() {
            let code = match e {
                RelationshipError::ParentChanged => ErrorCode::Aborted,
                RelationshipError::Missing => ErrorCode::NotFound,
                RelationshipError::AlreadyExists => ErrorCode::AlreadyExists,
                RelationshipError::InvalidAnchor => ErrorCode::InvalidArgument,
                RelationshipError::Cycle | RelationshipError::HierarchyDepth | RelationshipError::ChildLimit => {
                    ErrorCode::FailedPrecondition
                }
                RelationshipError::InvalidEvent => ErrorCode::Internal,
            };
            return ConnectError::new(code, e.to_string());
        }
    }
    service_error(error)
}

fn output(result: IssueRelationships) -> api::IssueRelationships {
    api::IssueRelationships {
        hierarchy_issues: result
            .hierarchy_issues
            .into_iter()
            .map(|(id, issue)| {
                (
                    id,
                    api::HierarchyIssue {
                        board_id: issue.board_id,
                        issue_id: issue.issue_id,
                        number: issue.number,
                        title: issue.title,
                        closed: issue.closed,
                        ..Default::default()
                    },
                )
            })
            .collect(),
        issue_id: result.issue_id,
        related_issue_ids: result.related,
        parent_issue_id: result.parent,
        child_issue_ids: result.children,
        blocks_issue_ids: result.blocks,
        blocked_by_issue_ids: result.blocked_by,
        duplicate_of_issue_id: result.duplicate_of,
        duplicate_issue_ids: result.duplicates,
        progress: Some(api::IssueProgress {
            total: result.progress.total,
            completed: result.progress.completed,
            percent_completed: result.progress.percent_completed,
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

impl Gateway {
    pub(super) async fn handle_get_issue_relationships(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueRelationshipsRequest>,
    ) -> ServiceResult<api::IssueRelationships> {
        let req = input.to_owned_message();
        self.caller(&ctx, &req.board_id).await?;
        let relationships = self
            .store
            .scoped_relationships(&req.board_id, &RequestCallers(self, &ctx), &req.issue_id)
            .await
            .map_err(relation_error)?;
        Response::ok(output(relationships))
    }

    pub(super) async fn handle_change_issue_relationships(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ChangeIssueRelationshipsRequest>,
    ) -> ServiceResult<api::IssueRelationships> {
        let req = input.to_owned_message();
        self.caller(&ctx, &req.board_id).await?;
        let action = match req.action.ok_or_else(|| invalid("relationship action is required"))? {
            Action::SetParent(v) => RelationshipAction::SetParent {
                parent: v.parent_issue_id,
                before: v.before_issue_id,
            },
            Action::RemoveParent(_) => RelationshipAction::RemoveParent,
            Action::AddRelated(v) => RelationshipAction::AddRelated { issue_id: v.issue_id },
            Action::RemoveRelated(v) => RelationshipAction::RemoveRelated { issue_id: v.issue_id },
            Action::ReorderChild(v) => RelationshipAction::ReorderChild {
                child: v.child_issue_id,
                before: v.before_issue_id,
            },
            Action::AddBlockedBy(v) => RelationshipAction::AddBlockedBy {
                blocker: v.blocker_issue_id,
            },
            Action::RemoveBlockedBy(v) => RelationshipAction::RemoveBlockedBy {
                blocker: v.blocker_issue_id,
            },
            Action::AddBlocks(v) => RelationshipAction::AddBlocks {
                blocked: v.blocked_issue_id,
            },
            Action::RemoveBlocks(v) => RelationshipAction::RemoveBlocks {
                blocked: v.blocked_issue_id,
            },
            Action::MarkDuplicate(v) => RelationshipAction::MarkDuplicate {
                canonical: v.canonical_issue_id,
            },
            Action::UnmarkDuplicate(_) => RelationshipAction::UnmarkDuplicate,
        };
        let relationships = self
            .store
            .change_scoped_relationship(&req.board_id, &RequestCallers(self, &ctx), &req.issue_id, action)
            .await
            .map_err(relation_error)?;
        Response::ok(output(relationships))
    }
}
