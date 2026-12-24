use std::sync::Arc;

use axum::{
    Json,
    extract::{
        Path, Request, State,
        rejection::{JsonRejection, PathRejection},
    },
};
use board_runtime::attachments::DirectUploadError;
use futures_util::StreamExt;
use http::{HeaderMap, StatusCode, header};
use serde::Deserialize;
use serde_json::Value;
use tokio::{fs::File, io::AsyncWriteExt};

use super::{attachment_error, authorize_scoped_file_access, authorize_scoped_upload};
use crate::vercel_reads::{ReadError, Reads, authenticate_scoped, validation::present};

use crate::vercel_reads::constants::{
    ATTACHMENTS_DIRECT_INVALID as INVALID, ATTACHMENTS_DIRECT_MISSING as MISSING,
    ATTACHMENTS_DIRECT_TOO_LARGE as TOO_LARGE, ATTACHMENTS_DIRECT_UPLOAD_KEY as UPLOAD_KEY,
    ATTACHMENTS_DIRECT_WORK_FILE as WORK_FILE,
};

#[derive(Deserialize)]
pub(crate) struct StartBody {
    #[serde(default, deserialize_with = "present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    r#type: Option<String>,
    size: usize,
}

pub(crate) async fn start(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Json<StartBody>, JsonRejection>,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    authorize_scoped_upload(&reads, &caller, scope.as_ref()).await?;
    let Json(body) = body.map_err(|_| INVALID)?;
    let ticket = reads
        .gateway
        .store
        .start_attachment_upload(
            &reads.board,
            &caller,
            body.name.as_deref(),
            body.r#type.as_deref(),
            body.size,
        )
        .await
        .map_err(direct_error)?;
    let base = reads.discovery["url"].as_str().ok_or(WORK_FILE)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(super::super::wire::encode(
            super::super::wire::AttachmentTicketResponse {
                url: format!("{base}/attachment-payloads/{}", ticket.id),
                id: ticket.id,
                headers: std::collections::BTreeMap::from([
                    (UPLOAD_KEY, ticket.key),
                    ("content-type", ticket.content_type),
                ]),
                expires_at: ticket.expires_at,
            },
        )?),
    ))
}

pub(crate) async fn put_payload(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<StatusCode, ReadError> {
    let Path(id) = path.map_err(|_| MISSING)?;
    let (parts, body) = request.into_parts();
    // A ticket alone permits a direct upload on the service API. A dashboard request also needs a live session.
    if reads.gateway.auth.trusted_proxy().is_some() {
        let (caller, scope) = authenticate_scoped(&reads, parts.headers.clone()).await?;
        authorize_scoped_upload(&reads, &caller, scope.as_ref()).await?;
    }
    let key = parts
        .headers
        .get(UPLOAD_KEY)
        .and_then(|value| value.to_str().ok())
        .ok_or(MISSING)?;
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let store = &reads.gateway.store;
    let admission = store
        .admit_attachment_upload(&reads.board, &id, key, content_type)
        .await
        .map_err(direct_error)?;
    let limit = admission.limit();
    if parts.headers.get(header::CONTENT_LENGTH).is_some_and(|value| {
        value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .is_some_and(|size| size > limit as u64)
    }) {
        return Err(TOO_LARGE);
    }

    let mut file = File::from_std(tempfile::tempfile().map_err(|_| WORK_FILE)?);
    let mut remaining = limit;
    let mut body = body.into_data_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| INVALID)?;
        remaining = remaining.checked_sub(chunk.len()).ok_or(TOO_LARGE)?;
        file.write_all(&chunk).await.map_err(|_| WORK_FILE)?;
    }
    file.flush().await.map_err(|_| WORK_FILE)?;
    store
        .upload_attachment_payload(&admission, &mut file)
        .await
        .map_err(direct_error)?;
    Ok(StatusCode::OK)
}

pub(crate) async fn finish(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Path(id) = path.map_err(|_| MISSING)?;
    authorize_scoped_file_access(&reads, &caller, scope.as_ref(), MISSING).await?;
    let attachment = reads
        .gateway
        .store
        .finish_attachment_upload(&reads.board, &caller, &id)
        .await
        .map_err(direct_error)?;
    Ok((
        StatusCode::CREATED,
        Json(crate::vercel_reads::wire::encode(
            crate::vercel_reads::wire::AttachmentResponse {
                attachment: super::super::attachment_view(&attachment),
            },
        )?),
    ))
}

fn direct_error(error: anyhow::Error) -> ReadError {
    match error.downcast_ref::<DirectUploadError>() {
        Some(DirectUploadError::Missing) => MISSING,
        Some(DirectUploadError::TooLarge) => ReadError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "direct uploads are at most 100 MB",
        ),
        Some(DirectUploadError::AlreadyUploaded) => {
            ReadError(StatusCode::CONFLICT, "already_uploaded", "the upload already has bytes")
        }
        Some(DirectUploadError::NotUploaded) => {
            ReadError(StatusCode::CONFLICT, "not_uploaded", "no bytes have been uploaded yet")
        }
        Some(DirectUploadError::SizeMismatch) => ReadError(
            StatusCode::BAD_REQUEST,
            "size_mismatch",
            "stored bytes do not match the size in the upload ticket",
        ),
        Some(DirectUploadError::ContentType) => ReadError(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "content-type must match the upload ticket",
        ),
        None => attachment_error(error),
    }
}
