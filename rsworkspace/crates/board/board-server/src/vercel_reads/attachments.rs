pub(super) mod direct;

use std::sync::Arc;

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, Request, State, rejection::PathRejection},
    response::{IntoResponse, Response},
};
use board_domain::board::{GrantScope, Permission};
use board_runtime::{
    Store,
    access::{AccessError, Caller},
    attachments::{ATTACHMENT_LIMIT, AttachmentError},
};
use http::{HeaderMap, StatusCode, header};
use percent_encoding::{percent_decode_str, utf8_percent_encode};
use serde_json::Value;
use tokio_util::io::ReaderStream;

use super::{ReadError, Reads, authenticate_scoped, scope::Scope};

use crate::vercel_reads::constants::{
    ATTACHMENTS_FILENAME_ENCODING as FILENAME_ENCODING, ATTACHMENTS_INVALID_FILENAME as INVALID_FILENAME,
    ATTACHMENTS_MISSING as MISSING, ATTACHMENTS_TOO_LARGE as TOO_LARGE,
};

pub(super) async fn upload(
    State(reads): State<Arc<Reads>>,
    request: Request,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (parts, body) = request.into_parts();
    let (caller, scope) = authenticate_scoped(&reads, parts.headers.clone()).await?;
    authorize_scoped_upload(&reads, &caller, scope.as_ref()).await?;
    upload_for(&reads.gateway.store, &reads.board, &caller, &parts.headers, body).await
}

async fn authorize_scoped_upload(reads: &Reads, caller: &Caller, scope: Option<&Scope>) -> Result<(), ReadError> {
    if let Some(scope) = scope
        && !scoped_permissions(reads, caller, scope)
            .await?
            .into_iter()
            .any(|permissions| permissions.contains(&Permission::Post))
    {
        return Err(attachment_error(AccessError::Denied.into()));
    }
    Ok(())
}

async fn authorize_scoped_file_access(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    missing: ReadError,
) -> Result<(), ReadError> {
    if let Some(scope) = scope
        && !scoped_permissions(reads, caller, scope)
            .await?
            .into_iter()
            .any(|permissions| !permissions.is_empty())
    {
        return Err(missing);
    }
    Ok(())
}

async fn scoped_permissions(
    reads: &Reads,
    caller: &Caller,
    scope: &Scope,
) -> Result<impl IntoIterator<Item = Vec<Permission>>, ReadError> {
    let state = reads
        .gateway
        .store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    Ok(scope.summary(state.access_summary(&caller.access))?.into_values())
}

async fn upload_for(
    store: &Store,
    board: &str,
    caller: &Caller,
    headers: &HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let name = match headers.get("x-board-filename") {
        Some(name) => Some(decode_filename(name.to_str().map_err(|_| INVALID_FILENAME)?)?),
        None => None,
    };
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok());
    let bytes = to_bytes(body, ATTACHMENT_LIMIT).await.map_err(|_| TOO_LARGE)?;
    let attachment = store
        .upload_attachment(board, caller, name.as_deref(), media_type, &bytes)
        .await
        .map_err(attachment_error)?;
    Ok((
        StatusCode::CREATED,
        Json(crate::vercel_reads::wire::encode(
            crate::vercel_reads::wire::AttachmentResponse {
                attachment: super::attachment_view(&attachment),
            },
        )?),
    ))
}

pub(super) async fn download(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Response, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Path(id) = path.map_err(|_| MISSING)?;
    authorize_scoped_file_access(&reads, &caller, scope.as_ref(), MISSING).await?;
    let scope = scope.as_ref().map(Scope::grant_scope);
    download_for(&reads.gateway.store, &reads.board, &caller, &id, scope.as_ref()).await
}

async fn download_for(
    store: &Store,
    board: &str,
    caller: &Caller,
    id: &str,
    scope: Option<&GrantScope>,
) -> Result<Response, ReadError> {
    let (attachment, object) = store
        .open_attachment_scoped(board, caller, id, scope)
        .await
        .map_err(attachment_error)?;
    let disposition = match attachment.content_type.as_str() {
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif" | "video/mp4" | "video/webm"
        | "text/plain" => "inline",
        _ => "attachment",
    };
    let name = utf8_percent_encode(&attachment.name, FILENAME_ENCODING);
    Ok((
        [
            (header::CONTENT_TYPE, attachment.content_type),
            (header::CONTENT_LENGTH, attachment.size.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("{disposition}; filename*=UTF-8''{name}"),
            ),
            (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            (header::CACHE_CONTROL, "private, no-store".into()),
        ],
        Body::from_stream(ReaderStream::new(object)),
    )
        .into_response())
}

pub(crate) fn native_attachment_routes() -> axum::Router<Arc<crate::Gateway>> {
    axum::Router::new()
        .route(
            "/v1alpha1/boards/{board}/attachments",
            axum::routing::post(native_upload),
        )
        .route(
            "/v1alpha1/boards/{board}/attachments/{id}",
            axum::routing::get(native_download),
        )
}

async fn native_upload(
    State(gateway): State<Arc<crate::Gateway>>,
    Path(board): Path<String>,
    request: Request,
) -> Response {
    let gateway = match gateway.for_board(&board).await {
        Ok(scoped) => scoped,
        Err(error) => return crate::wire_error::failure(error),
    };
    let (parts, body) = request.into_parts();
    let caller = match gateway
        .caller(&connectrpc::RequestContext::new(parts.headers.clone()), &board)
        .await
    {
        Ok(caller) => caller,
        Err(error) => return crate::wire_error::failure(error),
    };
    upload_for(&gateway.store, &board, &caller, &parts.headers, body)
        .await
        .into_response()
}

async fn native_download(
    State(gateway): State<Arc<crate::Gateway>>,
    Path((board, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let gateway = match gateway.for_board(&board).await {
        Ok(scoped) => scoped,
        Err(error) => return crate::wire_error::failure(error),
    };
    let caller = match gateway.caller(&connectrpc::RequestContext::new(headers), &board).await {
        Ok(caller) => caller,
        Err(error) => return crate::wire_error::failure(error),
    };
    download_for(&gateway.store, &board, &caller, &id, None)
        .await
        .into_response()
}

fn decode_filename(value: &str) -> Result<std::borrow::Cow<'_, str>, ReadError> {
    let bytes = value.as_bytes();
    if bytes.iter().enumerate().any(|(index, byte)| {
        *byte == b'%'
            && !bytes
                .get(index + 1..index + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    }) {
        return Err(INVALID_FILENAME);
    }
    percent_decode_str(value).decode_utf8().map_err(|_| INVALID_FILENAME)
}

pub(super) fn attachment_error(error: anyhow::Error) -> ReadError {
    match error.downcast_ref::<AttachmentError>() {
        Some(AttachmentError::Missing) => MISSING,
        Some(AttachmentError::Empty) => ReadError(StatusCode::BAD_REQUEST, "invalid_request", "the file is empty"),
        Some(AttachmentError::TooLarge) => TOO_LARGE,
        Some(AttachmentError::DotFile) => ReadError(
            StatusCode::BAD_REQUEST,
            "invalid_attachment",
            "attachment names can't start with a dot",
        ),
        Some(AttachmentError::InvisibleName) => ReadError(
            StatusCode::BAD_REQUEST,
            "invalid_attachment",
            "attachment names can't hold invisible formatting characters",
        ),
        None if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::Denied)) => ReadError(
            StatusCode::FORBIDDEN,
            "forbidden",
            "uploading a file requires post access",
        ),
        None => ReadError(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "attachment storage is unavailable",
        ),
    }
}
