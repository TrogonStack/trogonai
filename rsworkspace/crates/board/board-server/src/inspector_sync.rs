use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use board_domain::{
    board::ConnectorSyncGrant,
    thread::{ConnectorDeliveryStateExt, SlackImportOrigin},
};
use connectrpc::RequestContext;
use http::{HeaderMap, header::CACHE_CONTROL};
use serde::Serialize;

use crate::{Gateway, rpc::service_error, wire_error::failure};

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

async fn project(
    gateway: &Gateway,
    caller: &board_runtime::access::Caller,
    board: &str,
    thread: &str,
) -> anyhow::Result<ExternalThread> {
    let state = gateway.store.read_thread(board, caller, thread).await?;
    let linked = state
        .root()
        .filter(|root| !root.is_deleted())
        .and_then(|root| root.slack_origin.as_option());
    let origin = linked.and_then(|metadata| {
        permalink(&metadata.key, metadata.origin.as_option()?).map(|url| ExternalOrigin {
            key: metadata.key.clone(),
            url,
        })
    });
    let messages = state
        .messages()
        .filter(|message| !message.is_deleted())
        .map(|message| {
            let origin_url = message.slack_origin.as_option().and_then(|metadata| {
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
            let copy_url = origin.as_ref().and(linked).and_then(|metadata| {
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
            });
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
