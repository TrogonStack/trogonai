use std::sync::Arc;

use axum::{
    Json,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
};
use board_domain::board::{ConnectorKey, Permission, Principal, project_workload_id};
use board_runtime::access::{Caller, actor_id};
use http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ReadError, Reads, authenticate_scoped, author_parts, identity, watchers};

const CONNECTOR_AUTHORIZATION: &str = "x-board-connector-authorization";
const FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "provider source access is forbidden",
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceAccessRequest {
    target: String,
}

#[derive(Serialize)]
struct SourceAccessResponse {
    principal: String,
    actor: String,
    owner: String,
    key: String,
    source: String,
    channel: String,
    target: String,
}

fn reference(reads: &Reads, caller: &Caller) -> Result<(String, String), ReadError> {
    if matches!(caller.access.principal, Principal::Person(_))
        && let Some((actor, _)) = identity::configured_user_actor(reads, &caller.actor(), Some(false), None)
    {
        let principal = author_parts(&actor).0.into_owned();
        return Ok((actor, principal));
    }
    if let Some(project) = identity::caller_project(reads, caller) {
        let principal = project_workload_id(&project.project_id, &project.environment).ok_or(ReadError::UNAVAILABLE)?;
        let workload = Principal::Workload(principal.clone().try_into().map_err(|_| ReadError::UNAVAILABLE)?);
        return Ok((actor_id(&workload, caller.profile.as_deref()), principal));
    }
    let actor = caller.actor();
    let details = caller.actor_profile();
    let actor = identity::actor_ref(&actor, details.as_ref()).into_owned();
    let (principal, _) = author_parts(&actor);
    let principal = principal.into_owned();
    Ok((actor, principal))
}

fn connector_headers(headers: &HeaderMap) -> Result<HeaderMap, ReadError> {
    let values = headers.get_all(CONNECTOR_AUTHORIZATION);
    let mut values = values.iter();
    let value = values.next().ok_or(ReadError::UNAUTHORIZED)?;
    if values.next().is_some() {
        return Err(ReadError::INVALID_QUERY);
    }
    let text = value.to_str().map_err(|_| ReadError::INVALID_QUERY)?;
    if !text.split_once(' ').is_some_and(|(scheme, token)| {
        scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() && !token.chars().any(char::is_whitespace)
    }) {
        return Err(ReadError::INVALID_QUERY);
    }
    let mut own = HeaderMap::new();
    own.insert(AUTHORIZATION, value.clone());
    Ok(own)
}

pub(super) async fn access(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    mut headers: HeaderMap,
    body: Result<Json<SourceAccessRequest>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    if headers.get_all(AUTHORIZATION).iter().count() > 1 {
        return Err(ReadError::INVALID_QUERY);
    }
    let connector_headers = connector_headers(&headers)?;
    headers.remove(CONNECTOR_AUTHORIZATION);
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    if scope.is_some() || caller.profile.is_some() || caller.access.delegated_cap.is_some() {
        return Err(FORBIDDEN);
    }
    let (connector, scope) = authenticate_scoped(&reads, connector_headers).await?;
    if scope.is_some() || connector.profile.is_some() || connector.access.delegated_cap.is_some() {
        return Err(FORBIDDEN);
    }
    let Principal::Workload(workload) = &connector.access.principal else {
        return Err(FORBIDDEN);
    };
    let Path(key) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    let key: ConnectorKey = key.try_into().map_err(|_| ReadError::INVALID_QUERY)?;
    let Json(body) = body.map_err(|_| ReadError::INVALID_QUERY)?;
    if body.target.is_empty() || body.target.encode_utf16().count() > 4000 {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let board = store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let access = board.access_summary(&caller.access);
    let manages = |rights: &std::collections::BTreeSet<Permission>| {
        rights.contains(&Permission::Read) && rights.contains(&Permission::Manage)
    };
    if board.name().is_none() || !access.get("*").is_some_and(manages) || !access.values().all(manages) {
        return Err(FORBIDDEN);
    }
    let queue = store.pull_watchers().await.map_err(|_| ReadError::UNAVAILABLE)?;
    let snapshot = queue
        .snapshot(&reads.board, &connector.access.principal)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let registered = snapshot
        .registration()
        .filter(|registration| registration.sync().iter().any(|entry| entry.key == key.as_str()))
        .ok_or(FORBIDDEN)?;
    let mut sources = board.connector_sources().filter(|binding| {
        binding.workload_id() == workload && binding.key() == key.as_str() && {
            let source = binding.external_channel().as_str();
            body.target == source
                || body
                    .target
                    .strip_prefix(source)
                    .is_some_and(|suffix| suffix.starts_with(':') && suffix.len() > 1)
        }
    });
    let source = sources.next().ok_or(FORBIDDEN)?;
    if sources.next().is_some() || !connector.can_sync(&board, source.channel(), key.as_str()) {
        return Err(FORBIDDEN);
    }
    if body.target != source.external_channel().as_str() {
        let admission = store
            .admit_connector_source(
                &reads.board,
                &connector,
                key.as_str(),
                source.external_channel().as_str(),
                &body.target,
            )
            .await
            .map_err(super::lookup_error)?;
        if admission.channel() != source.channel() {
            return Err(FORBIDDEN);
        }
    }
    let (actor, principal) = reference(&reads, &caller)?;
    Ok(Json(super::wire::encode(SourceAccessResponse {
        principal,
        actor,
        owner: watchers::registration_owner(&reads, registered),
        key: key.as_str().to_owned(),
        source: source.external_channel().as_str().to_owned(),
        channel: source.channel().as_str().to_owned(),
        target: body.target,
    })?))
}
