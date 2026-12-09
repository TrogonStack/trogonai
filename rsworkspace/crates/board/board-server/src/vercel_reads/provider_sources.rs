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

use super::{
    ReadError, Reads, authenticate_scoped, author_parts,
    constants::{
        PROVIDER_SOURCES_CONNECTOR_AUTHORIZATION as CONNECTOR_AUTHORIZATION, PROVIDER_SOURCES_FORBIDDEN as FORBIDDEN,
    },
    identity, watchers,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceAccessRequest {
    target: String,
    message: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

fn source_lookup_error(error: anyhow::Error) -> ReadError {
    let mapped = super::lookup_error(error);
    if mapped.0 == StatusCode::NOT_FOUND {
        FORBIDDEN
    } else {
        mapped
    }
}

async fn retained_root(
    reads: &Reads,
    caller: &Caller,
    target: &str,
    message: Option<&str>,
) -> Result<Option<String>, ReadError> {
    let store = &reads.gateway.store;
    let mut found = store
        .connector_retained_location(&reads.board, caller, target, message)
        .await
        .map_err(source_lookup_error)?;
    if found.is_none() && message.is_some() {
        found = store
            .connector_retained_location(&reads.board, caller, target, None)
            .await
            .map_err(source_lookup_error)?;
    }
    Ok(found.map(|(root, _)| root))
}

pub(super) fn reference(reads: &Reads, caller: &Caller) -> Result<(String, String), ReadError> {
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

pub(super) fn connector_headers(headers: &HeaderMap) -> Result<HeaderMap, ReadError> {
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
    if body.target.is_empty()
        || body.target.encode_utf16().count() > 4000
        || body
            .message
            .as_ref()
            .is_some_and(|message| !(1..=300).contains(&message.encode_utf16().count()) || message.contains('\0'))
    {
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
    let platform = registered
        .sync()
        .iter()
        .find(|entry| entry.key == key.as_str())
        .ok_or(FORBIDDEN)?
        .platform
        .as_str();
    let bindings: Vec<_> = board
        .connector_sources()
        .filter(|binding| binding.workload_id() == workload && binding.key() == key.as_str())
        .collect();
    let slack_source = (platform == "slack")
        .then(|| super::slack_input::external_thread(&body.target))
        .flatten()
        .filter(|(target_key, _)| *target_key == key.as_str())
        .map(|(_, source)| source);
    let mut candidates: Vec<_> = bindings
        .iter()
        .copied()
        .filter(|binding| {
            binding.external_channel().as_str() == body.target
                || slack_source == Some(binding.external_channel().as_str())
        })
        .collect();
    if candidates.len() > 1 {
        return Err(FORBIDDEN);
    }
    let mut retained = None;
    if candidates.is_empty()
        && let Some(root) = retained_root(&reads, &connector, &body.target, body.message.as_deref()).await?
    {
        let state = store
            .read_thread(&reads.board, &connector, &root)
            .await
            .map_err(super::lookup_error)?;
        let channel = state.channel.as_deref().ok_or(FORBIDDEN)?;
        let imported = state
            .root()
            .filter(|message| connector.authored_message(&message.author))
            .and_then(|message| message.sync_import.as_option())
            .filter(|metadata| {
                metadata
                    .key
                    .as_option()
                    .is_some_and(|stored| stored.value == key.as_str())
            })
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.channel());
        let owner = trogonai_proto::board::v1::PrincipalId {
            value: workload.as_str().to_owned(),
        };
        let copies = state.connector_delivery().external(&owner);
        candidates = bindings
            .iter()
            .copied()
            .filter(|binding| {
                binding.channel().as_str() == channel
                    && (imported == Some(binding.external_channel().as_str())
                        || copies.iter().any(|(target, external)| {
                            external.as_str() == body.target && target.as_str() == binding.external_channel().as_str()
                        }))
            })
            .collect();
        retained = Some(root);
    }
    let [source] = candidates.as_slice() else {
        return Err(FORBIDDEN);
    };
    if !connector.can_sync(&board, source.channel(), key.as_str()) {
        return Err(FORBIDDEN);
    }
    if body.target != source.external_channel().as_str() {
        let retained = match retained {
            Some(root) => Some(root),
            None => retained_root(&reads, &connector, &body.target, body.message.as_deref()).await?,
        };
        if let Some(root) = retained {
            let state = store
                .read_thread(&reads.board, &connector, &root)
                .await
                .map_err(source_lookup_error)?;
            if state.channel.as_deref() != Some(source.channel().as_str()) {
                return Err(FORBIDDEN);
            }
        } else {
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
        message: body.message,
    })?))
}
