use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use board_domain::{
    board::{ChannelPath, ConnectorSyncGrant, Principal, PrincipalId},
    thread::{
        ConnectorDeliveryStateExt, ConnectorImportMetadata, ConnectorOrigin, ConnectorTarget, Message,
        SlackImportOrigin, ThreadState,
    },
};
use connectrpc::RequestContext;
use http::{HeaderMap, header::CACHE_CONTROL};
use serde::Serialize;

use crate::{Gateway, rpc::service_error, wire_error::failure};

#[cfg(test)]
mod tests;

#[derive(Serialize)]
struct ExternalOrigin {
    key: String,
    url: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalMessage {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    copy_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExternalThread {
    thread_id: String,
    origin: Option<ExternalOrigin>,
    messages: Vec<ExternalMessage>,
}

#[derive(Clone, Debug, PartialEq)]
struct SlackThread {
    key: String,
    origin: SlackImportOrigin,
    owner: PrincipalId,
}

impl SlackThread {
    fn message_origin(&self, metadata: &ConnectorImportMetadata, author: &str) -> Option<SlackImportOrigin> {
        let key = metadata.key.as_option()?;
        let origin = metadata.origin.as_option()?;
        (key.value == self.key
            && actor_owned_by(author, &self.owner)
            && origin.thread == self.origin.thread
            && origin.channel.as_deref() == Some(self.origin.channel.as_str()))
        .then(|| connector_origin(origin))?
    }
}

fn timestamp(value: &str) -> bool {
    value.split_once('.').is_some_and(|(seconds, fraction)| {
        (1..=16).contains(&seconds.len())
            && fraction.len() == 6
            && seconds
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
    })
}

fn permalink(key: &str, origin: &SlackImportOrigin) -> Option<String> {
    let channel = origin.channel.strip_prefix(key)?.strip_prefix(':')?;
    let (thread_channel, thread_time) = origin.thread.rsplit_once(':')?;
    (ConnectorSyncGrant::valid_key(key)
        && (2..=32).contains(&channel.len())
        && (channel.starts_with('C') || channel.starts_with('G'))
        && channel
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        && thread_channel == origin.channel
        && timestamp(thread_time)
        && timestamp(&origin.message))
    .then(|| {
        format!(
            "https://app.slack.com/archives/{channel}/p{}",
            origin.message.replace('.', "")
        )
    })
}

fn connector_origin(origin: &ConnectorOrigin) -> Option<SlackImportOrigin> {
    Some(SlackImportOrigin {
        channel: origin.channel.clone()?,
        thread: origin.thread.clone(),
        message: origin.message.clone(),
    })
}

fn actor_owned_by(author: &str, owner: &PrincipalId) -> bool {
    let principal = owner.as_str().replace('%', "%25").replace('+', "%2B");
    author == principal
        || author
            .strip_prefix(&principal)
            .is_some_and(|suffix| suffix.starts_with('+'))
}

fn slack_thread_from_registration(
    metadata: &ConnectorImportMetadata,
    author: &str,
    bound_workload: &PrincipalId,
    registration_owner: &Principal,
    registrations: &[board_runtime::pull_watchers::SyncRegistration],
) -> Option<SlackThread> {
    let Principal::Workload(registered_workload) = registration_owner else {
        return None;
    };
    if registered_workload != bound_workload || !actor_owned_by(author, bound_workload) {
        return None;
    }
    let key = metadata.key.as_option()?;
    if !registrations
        .iter()
        .any(|entry| entry.key == key.value && entry.platform == "slack")
    {
        return None;
    }
    let origin = connector_origin(metadata.origin.as_option()?)?;
    Some(SlackThread {
        key: key.value.clone(),
        origin,
        owner: bound_workload.clone(),
    })
}

async fn imported_slack_thread(
    gateway: &Gateway,
    board: &str,
    state: &ThreadState,
    root: &Message,
) -> anyhow::Result<Option<SlackThread>> {
    let Some(metadata) = root.sync_import.as_option() else {
        return Ok(None);
    };
    let Some(key) = metadata.key.as_option() else {
        return Ok(None);
    };
    let Some(channel) = state.channel.as_deref() else {
        return Ok(None);
    };
    let Ok(channel) = channel.parse::<ChannelPath>() else {
        return Ok(None);
    };
    let board_state = gateway.store.board_state(board).await?;
    let Some(workload) = board_state.connector_sync_workload(&channel, &key.value).cloned() else {
        return Ok(None);
    };
    let owner = Principal::Workload(workload.clone());
    let snapshot = gateway.store.pull_watchers().await?.snapshot(board, &owner).await?;
    let Some(registration) = snapshot.registration() else {
        return Ok(None);
    };
    Ok(slack_thread_from_registration(
        metadata,
        &root.author,
        &workload,
        registration.owner(),
        registration.sync(),
    ))
}

async fn project(
    gateway: &Gateway,
    caller: &board_runtime::access::Caller,
    board: &str,
    thread: &str,
) -> anyhow::Result<ExternalThread> {
    let state = gateway.store.read_thread(board, caller, thread).await?;
    let root = state.root().filter(|root| !root.is_deleted());
    let linked = root.and_then(|root| root.slack_origin.as_option());
    let imported = match root {
        Some(root) if linked.is_none() => imported_slack_thread(gateway, board, &state, root).await?,
        _ => None,
    };
    let origin = linked
        .and_then(|metadata| {
            permalink(&metadata.key, metadata.origin.as_option()?).map(|url| ExternalOrigin {
                key: metadata.key.clone(),
                url,
            })
        })
        .or_else(|| {
            let linked = imported.as_ref()?;
            let url = permalink(&linked.key, &linked.origin)?;
            Some(ExternalOrigin {
                key: linked.key.clone(),
                url,
            })
        });
    let messages = state
        .messages()
        .filter(|message| !message.is_deleted())
        .map(|message| {
            let legacy_origin_url = message.slack_origin.as_option().and_then(|metadata| {
                linked
                    .filter(|root| {
                        root.key == metadata.key
                            && root.origin.as_option().map(|origin| &origin.thread)
                                == metadata.origin.as_option().map(|origin| &origin.thread)
                            && root.origin.as_option().map(|origin| &origin.channel)
                                == metadata.origin.as_option().map(|origin| &origin.channel)
                    })
                    .and_then(|_| permalink(&metadata.key, metadata.origin.as_option()?))
            });
            let imported_origin = imported
                .as_ref()
                .and_then(|linked| linked.message_origin(message.sync_import.as_option()?, &message.author));
            let origin_url = legacy_origin_url.or_else(|| {
                let linked = imported.as_ref()?;
                permalink(&linked.key, imported_origin.as_ref()?)
            });
            let copy_url = if let Some(metadata) = linked {
                origin.as_ref().and_then(|_| {
                    let root = metadata.origin.as_option()?;
                    let copy = state.connector_delivery().delivered_copy(&message.id, &root.thread)?;
                    permalink(
                        &metadata.key,
                        &SlackImportOrigin {
                            channel: root.channel.clone(),
                            thread: copy.thread().value.clone(),
                            message: copy.message().to_owned(),
                        },
                    )
                })
            } else if let Some(linked) = imported.as_ref() {
                origin.as_ref().and_then(|_| {
                    let owner = trogonai_proto::board::v1::PrincipalId {
                        value: linked.owner.as_str().to_owned(),
                    };
                    let copies = state.connector_delivery().copies(&owner, &message.id);
                    let target = ConnectorTarget {
                        value: linked.origin.thread.clone(),
                    };
                    let (copy, _) = copies.get(&target)?;
                    permalink(
                        &linked.key,
                        &SlackImportOrigin {
                            channel: linked.origin.channel.clone(),
                            thread: copy.thread().value.clone(),
                            message: copy.message().to_owned(),
                        },
                    )
                })
            } else {
                None
            };
            ExternalMessage {
                id: message.id.clone(),
                origin_url,
                copy_url,
            }
        })
        .collect();
    Ok(ExternalThread {
        thread_id: thread.into(),
        origin,
        messages,
    })
}

pub(crate) async fn read(
    State(gateway): State<Arc<Gateway>>,
    Path((board, thread)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let gateway = match gateway.for_board(&board).await {
        Ok(scoped) => scoped,
        Err(error) => return failure(error),
    };
    let caller = match gateway.caller(&RequestContext::new(headers), &board).await {
        Ok(caller) => caller,
        Err(error) => return failure(error),
    };
    match project(&gateway, &caller, &board, &thread).await {
        Ok(projection) => ([(CACHE_CONTROL, "private, no-store")], Json(projection)).into_response(),
        Err(error) => failure(service_error(error)),
    }
}
