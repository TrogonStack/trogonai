use super::{api, invalid, issue_relationships::RequestCallers, issues::status_out, service_error};
use crate::Gateway;
use api::change_board_project_request::Action;
use board_domain::project::{ProjectError, ProjectHealth, ProjectLifecycle, ProjectMilestone};
use board_runtime::projects::{MembershipRequest, NewHealthUpdate, NewProject, ProjectDetailsUpdate, ProjectView};
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};

fn project_error(error: anyhow::Error) -> ConnectError {
    let Some(cause) = error.chain().find_map(|e| e.downcast_ref::<ProjectError>()) else {
        return service_error(error);
    };
    let code = match cause {
        ProjectError::Missing => ErrorCode::NotFound,
        ProjectError::AlreadyExists => ErrorCode::AlreadyExists,
        ProjectError::RevisionConflict => ErrorCode::Aborted,
        ProjectError::Denied | ProjectError::TenantMismatch => ErrorCode::PermissionDenied,
        ProjectError::Invalid(_) => ErrorCode::InvalidArgument,
        ProjectError::Unchanged => ErrorCode::FailedPrecondition,
    };
    ConnectError::new(code, cause.to_string())
}

fn output(view: ProjectView) -> api::BoardProject {
    let project = view.project;
    let progress = view.progress;
    api::BoardProject {
        latest_health_update_id: project.latest_health_update().map(|update| update.id.clone()),
        id: project.id,
        home_board_id: project.home_board_id,
        revision: project.revision,
        name: project.name,
        outcome: project.outcome,
        lead_id: project.lead_id,
        start_date: project.start_date,
        target_date: project.target_date,
        lifecycle: project.lifecycle.as_str().into(),
        can_edit: view.can_edit,
        milestones: project
            .milestones
            .into_iter()
            .map(|marker| api::ProjectMilestone {
                id: marker.id,
                name: marker.name,
                date: marker.date,
                position: marker.position,
                ..Default::default()
            })
            .collect(),
        health_updates: project
            .health_updates
            .into_iter()
            .map(|update| api::ProjectHealthUpdate {
                id: update.id,
                author: update.author,
                health: update.health.as_str().into(),
                explanation: update.explanation,
                occurred_on: update.occurred_on,
                created_at_ms: update.created_at_ms,
                ..Default::default()
            })
            .collect(),
        members: view
            .members
            .into_iter()
            .map(|member| api::ProjectMember {
                board_id: member.board_id,
                issue_id: member.issue_id,
                number: member.number,
                title: member.title,
                status: status_out(&member.status).into(),
                workflow_step_id: member.workflow_step_id,
                planned_start_date: member.planned_start_date,
                planned_target_date: member.planned_target_date,
                ..Default::default()
            })
            .collect(),
        progress: Some(api::ProjectProgress {
            calculation_scope: progress.calculation_scope,
            visible_members: progress.visible_members,
            eligible_members: progress.eligible_members,
            completed_members: progress.completed_members,
            percent_completed: progress.percent_completed,
            ..Default::default()
        })
        .into(),
        ..Default::default()
    }
}

fn changed_date(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

impl Gateway {
    pub(super) async fn handle_list_board_projects(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListBoardProjectsRequest>,
    ) -> ServiceResult<api::BoardProjects> {
        let viewer = self.caller(&ctx, input.board_id).await?;
        let projects = self
            .store
            .list_projects(&RequestCallers(self, &ctx), &viewer)
            .await
            .map_err(project_error)?;
        Response::ok(api::BoardProjects {
            projects: projects.into_iter().map(output).collect(),
            ..Default::default()
        })
    }

    pub(super) async fn handle_get_board_project(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetBoardProjectRequest>,
    ) -> ServiceResult<api::BoardProject> {
        let viewer = self.caller(&ctx, input.board_id).await?;
        let view = self
            .store
            .get_project(&RequestCallers(self, &ctx), &viewer, input.project_id)
            .await
            .map_err(project_error)?;
        Response::ok(output(view))
    }

    pub(super) async fn handle_create_board_project(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CreateBoardProjectRequest>,
    ) -> ServiceResult<api::BoardProject> {
        let req = input.to_owned_message();
        let viewer = self.caller(&ctx, &req.board_id).await?;
        let view = self
            .store
            .create_project(
                &RequestCallers(self, &ctx),
                &viewer,
                NewProject {
                    id: req.project_id,
                    home_board_id: req.board_id,
                    name: req.name,
                    outcome: req.outcome,
                    lead_id: req.lead_id,
                    start_date: req.start_date,
                    target_date: req.target_date,
                },
            )
            .await
            .map_err(project_error)?;
        Response::ok(output(view))
    }

    pub(super) async fn handle_change_board_project(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ChangeBoardProjectRequest>,
    ) -> ServiceResult<api::BoardProject> {
        let req = input.to_owned_message();
        let viewer = self.caller(&ctx, &req.board_id).await?;
        let callers = &RequestCallers(self, &ctx);
        let id = &req.project_id;
        let revision = req.if_revision;
        let view = match req.action.ok_or_else(|| invalid("project action is required"))? {
            Action::Details(v) => {
                self.store
                    .update_project(
                        callers,
                        &viewer,
                        id,
                        revision,
                        ProjectDetailsUpdate {
                            name: v.name,
                            outcome: v.outcome,
                            lead_id: v.lead_id,
                            start_date: v.start_date.map(changed_date),
                            target_date: v.target_date.map(changed_date),
                        },
                    )
                    .await
            }
            Action::Link(v) => {
                let issues = v
                    .issues
                    .into_iter()
                    .map(|issue| MembershipRequest {
                        board_id: issue.board_id,
                        issue_id: issue.issue_id,
                        planned_start_date: issue.planned_start_date,
                        planned_target_date: issue.planned_target_date,
                    })
                    .collect();
                self.store
                    .link_project_issues(callers, &viewer, id, revision, issues)
                    .await
            }
            Action::Unlink(v) => {
                self.store
                    .unlink_project_issue(callers, &viewer, id, revision, &v.board_id, &v.issue_id)
                    .await
            }
            Action::HealthUpdate(v) => {
                let health = ProjectHealth::parse(&v.health).ok_or_else(|| invalid("invalid project health"))?;
                self.store
                    .post_project_health(
                        callers,
                        &viewer,
                        id,
                        revision,
                        NewHealthUpdate {
                            id: v.id,
                            health,
                            explanation: v.explanation,
                            occurred_on: v.occurred_on,
                        },
                    )
                    .await
            }
            Action::Lifecycle(v) => {
                let lifecycle = ProjectLifecycle::parse(&v).ok_or_else(|| invalid("invalid project lifecycle"))?;
                self.store
                    .set_project_lifecycle(callers, &viewer, id, revision, lifecycle)
                    .await
            }
            Action::SaveMilestone(v) => {
                self.store
                    .save_project_milestone(
                        callers,
                        &viewer,
                        id,
                        revision,
                        ProjectMilestone {
                            id: v.id,
                            name: v.name,
                            date: v.date,
                            position: v.position,
                        },
                    )
                    .await
            }
            Action::RemoveMilestone(v) => {
                self.store
                    .delete_project_milestone(callers, &viewer, id, revision, &v)
                    .await
            }
        }
        .map_err(project_error)?;
        Response::ok(output(view))
    }
}
