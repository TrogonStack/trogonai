use std::{collections::BTreeMap, sync::Arc};

use anyhow::Result;
use connectrpc::{ConnectError, ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};
use http::{HeaderMap, header::ORIGIN};
use serde::Deserialize;
use trogon_dashboard_auth::proxy::TrustedProxy;

use crate::{api, engine::Engine};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Viewer,
    Operator,
    Reviewer,
    Admin,
}

#[derive(Clone, Copy)]
enum Access {
    Read,
    Operate,
    Review,
    Manage,
}

impl Role {
    fn permits(self, access: Access) -> bool {
        matches!(
            (self, access),
            (_, Access::Read) | (Self::Admin, _) | (Self::Operator, Access::Operate) | (Self::Reviewer, Access::Review)
        )
    }
}

pub struct Gateway {
    pub engine: Arc<Engine>,
    pub proxy: TrustedProxy,
    pub origin: String,
    pub members: BTreeMap<String, Role>,
}

fn same_origin(headers: &HeaderMap, expected: &str) -> bool {
    let mut origins = headers.get_all(ORIGIN).iter();
    matches!((origins.next(),origins.next()),(Some(value),None) if value.as_bytes()==expected.as_bytes())
}

impl Gateway {
    async fn call<T: Send + 'static>(
        &self,
        ctx: RequestContext,
        access: Access,
        operation: impl FnOnce(&Engine, &str) -> Result<T> + Send + 'static,
    ) -> Result<T, ConnectError> {
        if !matches!(access, Access::Read) && !same_origin(ctx.headers(), &self.origin) {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "invalid origin"));
        }
        let identity = self
            .proxy
            .authenticate(ctx.headers())
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unauthenticated, "sign in required"))?;
        let actor = &identity.session().subject;
        if !self.members.get(actor).is_some_and(|role| role.permits(access)) {
            return Err(ConnectError::new(ErrorCode::PermissionDenied, "workflow access denied"));
        }
        let engine = self.engine.clone();
        tokio::task::spawn_blocking(move || {
            if !identity.is_live() {
                return Err(ConnectError::new(ErrorCode::Unauthenticated, "sign in expired"));
            }
            operation(&engine, &identity.session().subject).map_err(|err| {
                if matches!(
                    err.downcast_ref::<rusqlite::Error>(),
                    Some(rusqlite::Error::QueryReturnedNoRows)
                ) {
                    ConnectError::new(ErrorCode::NotFound, "workflow or revision not found")
                } else {
                    ConnectError::new(
                        ErrorCode::FailedPrecondition,
                        "check the recipe, agent profile, inputs and current revision",
                    )
                }
            })
        })
        .await
        .map_err(|_| ConnectError::new(ErrorCode::Internal, "workflow service unavailable"))?
    }
}

#[allow(refining_impl_trait)]
impl api::WorkflowManagementService for Gateway {
    async fn list_workflows(
        &self,
        ctx: RequestContext,
        _: ServiceRequest<'_, api::ListWorkflowsRequest>,
    ) -> ServiceResult<api::ListWorkflowsResponse> {
        let workflows = self.call(ctx, Access::Read, |e, _| e.catalog.list()).await?;
        Response::ok(api::ListWorkflowsResponse {
            workflows,
            ..Default::default()
        })
    }
    async fn save_workflow(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveWorkflowRequest>,
    ) -> ServiceResult<api::SaveWorkflowResponse> {
        let p = input.to_owned_message();
        let workflow = self.call(ctx, Access::Manage, move |e, a| e.catalog.save(a, p)).await?;
        Response::ok(api::SaveWorkflowResponse {
            workflow: workflow.into(),
            ..Default::default()
        })
    }
    async fn delete_workflow(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteWorkflowRequest>,
    ) -> ServiceResult<api::DeleteWorkflowResponse> {
        let p = input.to_owned_message();
        self.call(ctx, Access::Manage, move |e, a| {
            e.catalog.delete(a, &p.name, &p.expected_revision)
        })
        .await?;
        Response::ok(api::DeleteWorkflowResponse::default())
    }
    async fn start_run(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::StartRunRequest>,
    ) -> ServiceResult<api::StartRunResponse> {
        let p = input.to_owned_message();
        let run = self
            .call(ctx, Access::Operate, move |e, a| e.catalog.start(a, p))
            .await?;
        Response::ok(api::StartRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }
    async fn list_runs(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListRunsRequest>,
    ) -> ServiceResult<api::ListRunsResponse> {
        let p = input.to_owned_message();
        let runs = self
            .call(ctx, Access::Read, move |e, _| e.catalog.history(&p.workflow))
            .await?;
        Response::ok(api::ListRunsResponse {
            runs,
            ..Default::default()
        })
    }
    async fn get_run(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetRunRequest>,
    ) -> ServiceResult<api::GetRunResponse> {
        let p = input.to_owned_message();
        let run = self.call(ctx, Access::Read, move |e, _| e.catalog.read(&p.id)).await?;
        Response::ok(api::GetRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }
    async fn control_run(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ControlRunRequest>,
    ) -> ServiceResult<api::ControlRunResponse> {
        let p = input.to_owned_message();
        let access = match p.action.as_str() {
            "publish" | "approve" | "reject" => Access::Review,
            "pause" | "resume" | "respond" => Access::Operate,
            _ => return Err(ConnectError::new(ErrorCode::InvalidArgument, "unknown workflow action")),
        };
        let run = self.call(ctx, access, move |e, a| e.control(a, p)).await?;
        Response::ok(api::ControlRunResponse {
            run: run.into(),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests;
