use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, RawQuery, State,
        rejection::{BytesRejection, PathRejection},
    },
};
use board_runtime::connector_delivery::{ConnectorAttachmentOutcome, ConnectorDeliveryError};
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
        .map_err(lookup_error)?;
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
    let copies: Map<String, Value> = records
        .into_iter()
        .map(|(id, record)| Ok((id, super::wire::encode(record)?)))
        .collect::<Result<_, ReadError>>()?;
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
