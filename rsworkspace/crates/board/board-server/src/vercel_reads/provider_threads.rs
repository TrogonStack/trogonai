use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
};
use board_domain::board::{ChannelPath, Permission, Principal};
use board_runtime::{
    access::Caller,
    connector_delivery::{ConnectorCopyRecord, ConnectorLocationLookup},
};
use http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ReadError, Reads, authenticate_scoped, lookup_error, provider_sources, scope::Scope, watchers};

const FORBIDDEN: ReadError = ReadError(
    StatusCode::FORBIDDEN,
    "forbidden",
    "provider helper access is forbidden",
);

struct Parties {
    caller: Caller,
    scope: Option<Scope>,
    connector: Caller,
    owner: String,
    keys: Vec<String>,
}

async fn parties(reads: &Reads, mut headers: HeaderMap) -> Result<Parties, ReadError> {
    if headers.get_all(AUTHORIZATION).iter().count() > 1 {
        return Err(ReadError::INVALID_QUERY);
    }
    let own = provider_sources::connector_headers(&headers)?;
    headers.remove("x-board-connector-authorization");
    let (caller, scope) = authenticate_scoped(reads, headers).await?;
    let (connector, own_scope) = authenticate_scoped(reads, own).await?;
    if own_scope.is_some()
        || connector.profile.is_some()
        || connector.access.delegated_cap.is_some()
        || !matches!(connector.access.principal, Principal::Workload(_))
    {
        return Err(FORBIDDEN);
    }
    let queue = reads
        .gateway
        .store
        .pull_watchers()
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let snapshot = queue
        .snapshot(&reads.board, &connector.access.principal)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let registered = snapshot.registration().ok_or(FORBIDDEN)?;
    Ok(Parties {
        caller,
        scope,
        connector,
        owner: watchers::registration_owner(reads, registered),
        keys: registered.sync().iter().map(|entry| entry.key.clone()).collect(),
    })
}

async fn readable(
    reads: &Reads,
    parties: &Parties,
    id: &str,
) -> Result<(String, board_domain::thread::ThreadState, ChannelPath, Caller), ReadError> {
    let store = &reads.gateway.store;
    let root = store
        .resolve_thread_id(&reads.board, &parties.caller.access, id)
        .await
        .map_err(lookup_error)?;
    let state = Box::pin(store.read_thread(&reads.board, &parties.caller, &root))
        .await
        .map_err(lookup_error)?;
    let channel: ChannelPath = state
        .channel
        .as_deref()
        .ok_or(ReadError::MISSING)?
        .parse()
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let reader = match &parties.scope {
        Some(scope) => scope.for_read(&parties.caller, &channel)?,
        None => parties.caller.clone(),
    };
    let state = Box::pin(store.read_thread(&reads.board, &reader, &root))
        .await
        .map_err(lookup_error)?;
    if state.channel.as_deref() != Some(channel.as_str()) || !state.messages.contains_key(id) {
        return Err(ReadError::MISSING);
    }
    Ok((root, state, channel, reader))
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Read,
    Typing,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThreadRequest {
    id: String,
    action: Action,
}

#[derive(Serialize)]
struct ThreadProof {
    principal: String,
    actor: String,
    owner: String,
    message: String,
    thread: String,
    channel: ChannelPath,
    targets: Vec<String>,
    external: BTreeMap<String, String>,
    copies: BTreeMap<String, ConnectorCopyRecord>,
    undelivered: BTreeMap<String, String>,
}

pub(super) async fn thread(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<ThreadRequest>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let parties = parties(&reads, headers).await?;
    let Json(request) = body.map_err(|_| ReadError::INVALID_QUERY)?;
    if request.id.is_empty() || request.id.len() > 128 {
        return Err(ReadError::INVALID_QUERY);
    }
    let (root, state, channel, reader) = Box::pin(readable(&reads, &parties, &request.id)).await?;
    let board = reads
        .gateway
        .store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    if request.action == Action::Typing {
        if state.root().is_none_or(|root| root.is_deleted())
            || state
                .messages
                .get(&request.id)
                .is_none_or(|message| message.is_deleted())
        {
            return Err(ReadError::MISSING);
        }
        if !board
            .resolve(&reader.access, &channel)
            .permissions
            .contains(&Permission::Post)
        {
            return Err(FORBIDDEN);
        }
    }
    let (actor, principal) = provider_sources::reference(&reads, &parties.caller)?;
    let mut proof = ThreadProof {
        principal,
        actor,
        owner: parties.owner.clone(),
        message: request.id.clone(),
        thread: root.clone(),
        channel: channel.clone(),
        targets: Vec::new(),
        external: BTreeMap::new(),
        copies: BTreeMap::new(),
        undelivered: BTreeMap::new(),
    };
    if parties
        .keys
        .iter()
        .any(|key| parties.connector.can_sync(&board, &channel, key))
    {
        let snapshot = Box::pin(reads.gateway.store.connector_retained_delivery(
            &reads.board,
            &parties.connector,
            &request.id,
        ))
        .await
        .map_err(lookup_error)?;
        if snapshot.link.root != root || snapshot.link.channel != channel {
            return Err(ReadError::MISSING);
        }
        proof.targets = snapshot.link.targets;
        proof.external = snapshot.link.external;
        proof.copies = snapshot.copies;
        proof.undelivered = snapshot.undelivered;
    }
    let (_, _, current_channel, _) = Box::pin(readable(&reads, &parties, &request.id)).await?;
    if current_channel != channel {
        return Err(ReadError::MISSING);
    }
    Ok(Json(super::wire::encode(proof)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocationRequest {
    key: String,
    thread: String,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkedRequest {
    locations: Vec<LocationRequest>,
}

#[derive(Serialize)]
struct LinkedProof {
    principal: String,
    actor: String,
    owner: String,
    key: String,
    thread: String,
    message: String,
}

pub(super) async fn linked(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<LinkedRequest>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let parties = parties(&reads, headers).await?;
    let Json(request) = body.map_err(|_| ReadError::INVALID_QUERY)?;
    if !(1..=4096).contains(&request.locations.len()) {
        return Err(ReadError::INVALID_QUERY);
    }
    let locations = request
        .locations
        .into_iter()
        .map(|entry| {
            ConnectorLocationLookup::new(entry.key, entry.thread, entry.message).map_err(|_| ReadError::INVALID_QUERY)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let located = Box::pin(reads.gateway.store.connector_retained_locations(
        &reads.board,
        &parties.connector,
        &locations,
    ))
    .await
    .map_err(lookup_error)?
    .ok_or(ReadError::MISSING)?;
    let (root, _, channel, _) = Box::pin(readable(&reads, &parties, &located.message)).await?;
    let board = reads
        .gateway
        .store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    if root != located.thread || !parties.connector.can_sync(&board, &channel, located.key.as_str()) {
        return Err(ReadError::MISSING);
    }
    let (actor, principal) = provider_sources::reference(&reads, &parties.caller)?;
    Ok(Json(super::wire::encode(LinkedProof {
        principal,
        actor,
        owner: parties.owner,
        key: located.key.into(),
        thread: located.thread,
        message: located.message,
    })?))
}
