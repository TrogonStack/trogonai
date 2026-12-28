mod constants;

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use buffa::Message;
use trogon_dashboard_auth::proxy::TrustedProxy;
use trogon_decider_runtime::{CommandPrincipal, PrincipalKind};
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::{GetTeamRequest, TenantId};

use crate::Membership;

struct Gateway {
    service: Arc<Membership>,
    proxy: TrustedProxy,
    origin: String,
    tenant: TenantId,
}

pub(super) fn router(service: Arc<Membership>, proxy: TrustedProxy, origin: String, tenant: TenantId) -> Router {
    Router::new()
        .route(constants::GET_TEAM, post(roster))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(Arc::new(Gateway {
            service,
            proxy,
            origin,
            tenant,
        }))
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
        TeamServiceError::InvalidInput => error(StatusCode::BAD_REQUEST, "invalid_argument"),
        TeamServiceError::NotFound => error(StatusCode::NOT_FOUND, "not_found"),
        TeamServiceError::Unavailable => error(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        TeamServiceError::HistoryLimit => error(StatusCode::TOO_MANY_REQUESTS, "resource_exhausted"),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

async fn roster(State(gateway): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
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
    let Ok(request) = GetTeamRequest::decode_from_slice(&body) else {
        return refused(TeamServiceError::InvalidInput);
    };
    let result = gateway.service.get_team(&caller, request).await;
    if !identity.is_live() {
        return error(StatusCode::UNAUTHORIZED, "unauthenticated");
    }
    match result {
        Ok(reply) => (
            [
                (header::CONTENT_TYPE, "application/proto"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            reply.encode_to_vec(),
        )
            .into_response(),
        Err(reason) => refused(reason),
    }
}

#[cfg(test)]
mod tests;
