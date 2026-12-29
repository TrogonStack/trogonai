mod constants;

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, MatchedPath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use buffa::Message;
use trogon_dashboard_auth::proxy::TrustedProxy;
use trogon_decider_runtime::{CommandPrincipal, PrincipalKind};
use trogon_team::TeamError;
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::{
    AddMemberRequest, ControlHandoffRequest, CreateTeamRequest, GetActivityRequest, GetHandoffHistoryRequest,
    GetReviewCycleRequest, GetTeamRequest, RemoveMemberRequest, TenantId,
};

use crate::{Membership, handoff::Host};

enum Operation {
    Activity(Option<String>),
    ReviewCycle(Option<String>),
    Control(ControlHandoffRequest),
}

struct Gateway {
    service: Arc<Membership>,
    proxy: TrustedProxy,
    origin: String,
    tenant: TenantId,
    peers: Option<Arc<Host>>,
    manage_team_membership: bool,
}

pub(super) fn status_routes() -> Router {
    Router::new().route(crate::check::LIVENESS_PATH, get(|| async { StatusCode::OK }))
}

pub(super) fn router(
    service: Arc<Membership>,
    proxy: TrustedProxy,
    origin: String,
    tenant: TenantId,
    peers: Option<Arc<Host>>,
    manage_team_membership: bool,
) -> Router {
    let mut routes = Router::new().route(constants::GET_TEAM, post(handle));
    if manage_team_membership {
        for method in constants::MEMBERSHIP_METHODS {
            routes = routes.route(method, post(handle));
        }
    }
    if peers.is_some() {
        routes = routes
            .route(constants::ACTIVITY, post(handle))
            .route(constants::GET_ROUTES, post(handle))
            .route(constants::SET_ROUTES, post(handle))
            .route(constants::HISTORY, post(handle))
            .route(constants::REVIEW_CYCLE, post(handle))
            .route(constants::CONTROL, post(handle));
        if peers.as_ref().is_some_and(|host| host.work_enabled()) {
            for (prefix, methods) in [
                (
                    constants::WORK,
                    &["OfferWork", "OfferPrivateWork", "GetWork", "CancelWork"][..],
                ),
                (constants::JOB, &["OpenJob", "GetJob", "CancelJob"][..]),
            ] {
                for method in methods {
                    routes = routes.route(&format!("{prefix}{method}"), post(handle));
                }
            }
        }
        if peers.as_ref().is_some_and(|host| host.manages_roles()) {
            for method in ["GetRoleGrant", "ReduceRoleGrant", "RevokeRoleGrant"] {
                routes = routes.route(&format!("{}{method}", constants::ROLE), post(handle));
            }
        }
        if peers.as_ref().is_some_and(|host| host.manages_delegations()) {
            for method in [
                "GetDelegation",
                "GrantDelegation",
                "ReduceDelegation",
                "RevokeDelegation",
            ] {
                routes = routes.route(&format!("{}{method}", constants::DELEGATION), post(handle));
            }
        }
        for method in constants::CHANNEL_METHODS {
            routes = routes.route(&format!("{}{method}", constants::CHANNEL), post(handle));
        }
        if peers.as_ref().is_some_and(|host| host.session_input_enabled()) {
            for method in constants::INPUT_METHODS {
                routes = routes.route(&format!("{}{method}", constants::INPUT), post(handle));
            }
        }
        if peers.as_ref().is_some_and(|host| host.tool_permissions_enabled()) {
            for method in constants::TOOL_PERMISSION_METHODS {
                routes = routes.route(&format!("{}{method}", constants::TOOL_PERMISSION), post(handle));
            }
        }
    }
    // Status stays outside Team auth and storage so probes never see privileged data.
    status_routes().merge(
        routes
            .layer(DefaultBodyLimit::max(64 * 1024))
            .with_state(Arc::new(Gateway {
                service,
                proxy,
                origin,
                tenant,
                peers,
                manage_team_membership,
            })),
    )
}

fn exact(headers: &HeaderMap, name: &str, value: &str) -> bool {
    let mut entries = headers.get_all(name).iter();
    matches!((entries.next(), entries.next()), (Some(entry), None) if entry.as_bytes() == value.as_bytes())
}

fn error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(std::collections::BTreeMap::from([("code", code)]))).into_response()
}

fn refused(reason: TeamServiceError) -> Response {
    match reason {
        TeamServiceError::Denied => error(StatusCode::FORBIDDEN, "permission_denied"),
        TeamServiceError::InvalidInput
        | TeamServiceError::Membership(
            TeamError::InvalidRevision | TeamError::InvalidScope | TeamError::InvalidMember,
        ) => error(StatusCode::BAD_REQUEST, "invalid_argument"),
        TeamServiceError::AgentUnavailable => error(StatusCode::BAD_REQUEST, "failed_precondition"),
        TeamServiceError::Conflict | TeamServiceError::Membership(TeamError::StaleRevision) => {
            error(StatusCode::CONFLICT, "aborted")
        }
        TeamServiceError::NotFound | TeamServiceError::Membership(TeamError::MissingTeam | TeamError::NotMember) => {
            error(StatusCode::NOT_FOUND, "not_found")
        }
        TeamServiceError::Membership(TeamError::AlreadyCreated | TeamError::AlreadyMember) => {
            error(StatusCode::CONFLICT, "already_exists")
        }
        TeamServiceError::Unavailable => error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        TeamServiceError::HistoryLimit | TeamServiceError::Membership(TeamError::HistoryLimit) => {
            error(StatusCode::TOO_MANY_REQUESTS, "resource_exhausted")
        }
        TeamServiceError::InvalidHistory
        | TeamServiceError::Membership(TeamError::MissingEvent | TeamError::InvalidSnapshot | TeamError::WrongStream) => {
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

async fn handle(State(gateway): State<Arc<Gateway>>, route: MatchedPath, headers: HeaderMap, body: Bytes) -> Response {
    if !exact(&headers, "origin", &gateway.origin) {
        return refused(TeamServiceError::Denied);
    }
    if !exact(&headers, "content-type", "application/proto")
        || !exact(&headers, "connect-protocol-version", "1")
        || headers.contains_key(header::CONTENT_ENCODING)
    {
        return error(StatusCode::BAD_REQUEST, "invalid_argument");
    }
    let Ok(identity) = gateway.proxy.authenticate(&headers).await else {
        return error(StatusCode::UNAUTHORIZED, "unauthenticated");
    };
    // Use the same issuer- and account-scoped caller ID as NATS admission.
    let Ok(actor) = identity.credential().claims().subject_principal() else {
        return refused(TeamServiceError::Denied);
    };
    if actor.kind() != PrincipalKind::Person {
        return refused(TeamServiceError::Denied);
    }
    let caller = TeamCaller::new(
        gateway.tenant.clone(),
        CommandPrincipal::new(actor.kind(), actor.principal_id()),
    );
    let result = gateway.dispatch(&caller, route.as_str(), &body).await;
    if !identity.is_live() {
        return error(StatusCode::UNAUTHORIZED, "unauthenticated");
    }
    match result {
        Ok(reply) => (
            [
                (header::CONTENT_TYPE, "application/proto"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            reply,
        )
            .into_response(),
        Err(reason) => refused(reason),
    }
}

impl Gateway {
    async fn dispatch(&self, caller: &TeamCaller, path: &str, body: &[u8]) -> Result<Vec<u8>, TeamServiceError> {
        let invalid = |_| TeamServiceError::InvalidInput;
        if path == constants::GET_TEAM {
            let request = GetTeamRequest::decode_from_slice(body).map_err(invalid)?;
            return Ok(self.service.get_team(caller, request).await?.encode_to_vec());
        }
        if self.manage_team_membership {
            match path {
                constants::CREATE_TEAM => {
                    let request = CreateTeamRequest::decode_from_slice(body).map_err(invalid)?;
                    return Ok(self.service.create_team(caller, request).await?.encode_to_vec());
                }
                constants::ADD_MEMBER => {
                    let request = AddMemberRequest::decode_from_slice(body).map_err(invalid)?;
                    return Ok(self.service.add_member(caller, request).await?.encode_to_vec());
                }
                constants::REMOVE_MEMBER => {
                    let request = RemoveMemberRequest::decode_from_slice(body).map_err(invalid)?;
                    return Ok(self.service.remove_member(caller, request).await?.encode_to_vec());
                }
                _ => {}
            }
        }
        let peers = self.peers.as_ref().ok_or(TeamServiceError::NotFound)?;
        if let Some(method) = path
            .strip_prefix(constants::WORK)
            .or_else(|| path.strip_prefix(constants::JOB))
        {
            return peers.person_work(&self.service, caller, method, body).await;
        }
        if let Some(method) = path.strip_prefix(constants::ROLE) {
            return peers
                .person_role(&self.service, caller, method, body)
                .await
                .map_err(|error| match error {
                    TeamServiceError::AgentUnavailable => TeamServiceError::Denied,
                    other => other,
                });
        }
        if let Some(method) = path.strip_prefix(constants::DELEGATION) {
            return peers
                .person_delegation(&self.service, caller, method, body)
                .await
                .map_err(|error| match error {
                    TeamServiceError::AgentUnavailable => TeamServiceError::Denied,
                    other => other,
                });
        }
        if let Some(method) = path.strip_prefix(constants::CHANNEL) {
            return peers.person_channel(&self.service, caller, method, body).await;
        }
        if let Some(method) = path.strip_prefix(constants::INPUT) {
            return peers.person_input(caller, method, body).await;
        }
        if let Some(method) = path.strip_prefix(constants::TOOL_PERMISSION) {
            return peers.person_tool_permission(caller, method, body).await;
        }
        if matches!(path, constants::GET_ROUTES | constants::SET_ROUTES) {
            return peers
                .direct_routes(&self.service, caller, path == constants::SET_ROUTES, body)
                .await;
        }
        if path == constants::HISTORY {
            let request = GetHandoffHistoryRequest::decode_from_slice(body).map_err(invalid)?;
            let query = GetTeamRequest {
                project_id: request.project_id,
                team_id: request.team_id,
            };
            let team = self.service.get_team(caller, query).await?.team;
            let scope = team.scope.as_option().ok_or(TeamServiceError::InvalidHistory)?;
            return Ok(peers
                .history(caller, scope, request.handoff_id.as_deref(), request.before_revision)
                .await?
                .encode_to_vec());
        }
        let (query, operation) = match path {
            constants::ACTIVITY => {
                let request = GetActivityRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    GetTeamRequest {
                        project_id: request.project_id,
                        team_id: request.team_id,
                    },
                    Operation::Activity(request.before_handoff_id),
                )
            }
            constants::REVIEW_CYCLE => {
                let request = GetReviewCycleRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    GetTeamRequest {
                        project_id: request.project_id,
                        team_id: request.team_id,
                    },
                    Operation::ReviewCycle(request.review_handoff_id),
                )
            }
            constants::CONTROL => {
                let command = ControlHandoffRequest::decode_from_slice(body).map_err(invalid)?;
                (
                    GetTeamRequest {
                        project_id: command.project_id.clone(),
                        team_id: command.team_id.clone(),
                    },
                    Operation::Control(command),
                )
            }
            _ => return Err(TeamServiceError::NotFound),
        };
        let team = self.service.get_team(caller, query).await?.team;
        let scope = team.scope.as_option().ok_or(TeamServiceError::InvalidHistory)?;
        match operation {
            Operation::ReviewCycle(id) => Ok(peers.review_cycle(caller, scope, id.as_deref()).await?.encode_to_vec()),
            Operation::Control(command) => Ok(peers.control(caller, scope, command).await?.encode_to_vec()),
            Operation::Activity(before) => Ok(peers.activity(caller, scope, before.as_deref()).await?.encode_to_vec()),
        }
    }
}

#[cfg(test)]
mod tests;
