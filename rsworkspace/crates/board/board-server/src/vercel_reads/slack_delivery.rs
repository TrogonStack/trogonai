use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, RawQuery, State,
        rejection::{BytesRejection, PathRejection},
    },
};
use board_runtime::slack_delivery::SlackCopy;
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{ReadError, Reads, lookup_error, slack, writes};

use crate::vercel_reads::constants::SLACK_DELIVERY_INVALID_RECEIPT as INVALID_RECEIPT;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    kind: String,
    message: String,
    target: String,
    external: SlackCopy,
}

fn valid_ref(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
}

pub(super) async fn thread(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = slack::connector(&reads, headers).await?;
    let Path(id) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    if !valid_ref(&id) {
        return Err(ReadError::INVALID_QUERY);
    }
    let link = reads
        .gateway
        .store
        .slack_thread_link(&reads.board, &caller, &id)
        .await
        .map_err(lookup_error)?;
    Ok(Json(super::wire::encode(super::wire::SlackThreadResponse {
        thread: link.root.clone(),
        root: link.root,
        channel: link.channel,
        targets: [link.target.clone()],
        external: BTreeMap::from([(link.target.clone(), link.target)]),
    })?))
}

pub(super) async fn copies(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ReadError> {
    let caller = slack::connector(&reads, headers).await?;
    let mut ids = BTreeSet::new();
    for (index, (key, id)) in url::form_urlencoded::parse(raw.as_deref().unwrap_or_default().as_bytes()).enumerate() {
        if index >= 100 || key != "message" || !valid_ref(&id) {
            return Err(ReadError::INVALID_QUERY);
        }
        ids.insert(id);
    }
    if ids.is_empty() {
        return Err(ReadError::INVALID_QUERY);
    }
    let mut copies = Map::new();
    for id in ids {
        match reads
            .gateway
            .store
            .slack_copy(&reads.board, &caller, &id)
            .await
            .map_err(lookup_error)
        {
            Ok(Some(copy)) => {
                let target = copy.thread.clone();
                copies.insert(id.into_owned(), super::wire::encode(BTreeMap::from([(target, copy)]))?);
            }
            Ok(None) | Err(ReadError(StatusCode::NOT_FOUND, _, _)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::CopiesResponse { copies },
    )?))
}

pub(super) async fn receipt(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = slack::connector(&reads, headers).await?;
    let input: Receipt = serde_json::from_slice(&body.map_err(|_| INVALID_RECEIPT)?).map_err(|_| INVALID_RECEIPT)?;
    if input.kind != "message" || !valid_ref(&input.message) || !slack::timestamp(&input.external.message) {
        return Err(INVALID_RECEIPT);
    }
    reads
        .gateway
        .store
        .record_slack_copy(&reads.board, &caller, &input.message, &input.target, input.external)
        .await
        .map_err(writes::write_error)?;
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::OkResponse { ok: true },
    )?))
}
