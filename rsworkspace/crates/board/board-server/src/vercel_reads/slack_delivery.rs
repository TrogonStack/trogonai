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
use board_runtime::{
    connector_delivery::{ConnectorAttachmentOutcome, ConnectorDeliveryError},
    slack_delivery::SlackCopy,
};
use http::{HeaderMap, StatusCode};
use serde_json::{Map, Value};

use super::{ReadError, Reads, connector_records, lookup_error, writes};

use crate::vercel_reads::constants::SLACK_DELIVERY_INVALID_RECEIPT as INVALID_RECEIPT;
mod receipts;

fn valid_ref(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
}

pub(super) async fn thread(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = connector_records::connector(&reads, headers).await?;
    let Path(id) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    if !valid_ref(&id) {
        return Err(ReadError::INVALID_QUERY);
    }
    let link = reads
        .gateway
        .store
        .connector_thread_link(&reads.board, &caller, &id)
        .await
        .map_err(lookup_error);
    let link = match link {
        Ok(link) => link,
        Err(ReadError(StatusCode::NOT_FOUND, _, _)) => {
            let link = reads
                .gateway
                .store
                .slack_thread_link(&reads.board, &caller, &id)
                .await
                .map_err(lookup_error)?;
            return Ok(Json(super::wire::encode(super::wire::SlackThreadResponse {
                thread: link.root.clone(),
                root: link.root,
                channel: link.channel,
                targets: vec![link.target.clone()],
                external: BTreeMap::from([(link.target.clone(), link.target)]),
            })?));
        }
        Err(error) => return Err(error),
    };
    Ok(Json(super::wire::encode(super::wire::SlackThreadResponse {
        thread: link.root.clone(),
        root: link.root,
        channel: link.channel,
        targets: link.targets,
        external: link.external,
    })?))
}

pub(super) async fn copies(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ReadError> {
    let caller = connector_records::connector(&reads, headers).await?;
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
    let records = reads
        .gateway
        .store
        .connector_copies(
            &reads.board,
            &caller,
            &ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
        )
        .await
        .map_err(lookup_error)?;
    let mut copies: Map<String, Value> = records
        .into_iter()
        .map(|(id, record)| Ok((id, super::wire::encode(record)?)))
        .collect::<Result<_, ReadError>>()?;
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
                let record = copies
                    .entry(id.into_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                record
                    .as_object_mut()
                    .ok_or(ReadError::UNAVAILABLE)?
                    .insert(target, super::wire::encode(copy)?);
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
    let caller = connector_records::connector(&reads, headers).await?;
    let input: receipts::Receipt =
        serde_json::from_slice(&body.map_err(|_| INVALID_RECEIPT)?).map_err(|_| INVALID_RECEIPT)?;
    if let Some((message, target, external)) = input.legacy_message()
        && reads
            .gateway
            .store
            .slack_thread_link(&reads.board, &caller, message)
            .await
            .is_ok()
    {
        if !connector_records::timestamp(&external.message) {
            return Err(INVALID_RECEIPT);
        }
        reads
            .gateway
            .store
            .record_slack_copy(
                &reads.board,
                &caller,
                message,
                target,
                SlackCopy {
                    thread: external.thread.as_str().into(),
                    message: external.message.clone(),
                },
            )
            .await
            .map_err(writes::write_error)?;
        return Ok(Json(super::wire::encode(super::wire::OkResponse { ok: true })?));
    }
    let outcome = reads
        .gateway
        .store
        .record_connector_receipt(&reads.board, &caller, input.try_into()?)
        .await
        .map_err(delivery_error)?;
    match outcome.attached {
        Some(attached) => Ok(Json(super::wire::encode(receipts::AttachedResponse {
            ok: true,
            attached: attached == ConnectorAttachmentOutcome::Attached,
        })?)),
        None => Ok(Json(super::wire::encode(super::wire::OkResponse { ok: true })?)),
    }
}

fn delivery_error(error: anyhow::Error) -> ReadError {
    match error.downcast_ref::<ConnectorDeliveryError>() {
        Some(ConnectorDeliveryError::AlreadySynced | ConnectorDeliveryError::Conflict) => ReadError(
            StatusCode::CONFLICT,
            "already_synced",
            "the external location is already synced",
        ),
        Some(ConnectorDeliveryError::NotTarget) => ReadError(
            StatusCode::BAD_REQUEST,
            "not_target",
            "the thread does not sync with this target",
        ),
        Some(ConnectorDeliveryError::Invalid) => INVALID_RECEIPT,
        _ => writes::write_error(error),
    }
}
