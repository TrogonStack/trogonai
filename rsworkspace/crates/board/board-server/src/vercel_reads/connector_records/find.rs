use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use board_runtime::access::AccessError;
use http::HeaderMap;
use serde::Deserialize;
use serde_json::Value;

use super::{ReadError, Reads, connector, import_error};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FindQuery {
    post: Option<String>,
    thread: Option<String>,
    message: Option<String>,
}

pub(crate) async fn find(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    query: Result<Query<FindQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = connector(&reads, headers).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let store = &reads.gateway.store;
    if let Some(post) = query.post {
        if query.thread.is_some() || query.message.is_some() || !bounded_text(&post, 200) {
            return Err(ReadError::INVALID_QUERY);
        }
        let found = store
            .find_connector_post(&reads.board, &caller, &post)
            .await
            .map_err(import_error)?;
        let (thread, message) = found.map_or((None, None), |(thread, message)| (Some(thread), Some(message)));
        return Ok(Json(super::super::wire::encode(
            super::super::wire::FindMessageResponse { thread, message },
        )?));
    }
    let thread = query.thread.ok_or(ReadError::INVALID_QUERY)?;
    if !(3..=300).contains(&thread.encode_utf16().count())
        || thread.contains('\0')
        || query
            .message
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.encode_utf16().count() > 300 || id.contains('\0'))
    {
        return Err(ReadError::INVALID_QUERY);
    }
    let found = match store
        .find_connector_root(&reads.board, &caller, &thread, query.message.as_deref())
        .await
    {
        Ok(found) => found,
        Err(error) if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::Denied)) => None,
        Err(error) => return Err(import_error(error)),
    };
    let (thread, message) = found.map_or((None, None), |(thread, message)| {
        (Some(thread), query.message.as_ref().map(|_| message))
    });
    Ok(Json(super::super::wire::encode(
        super::super::wire::FindMessageResponse { thread, message },
    )?))
}

fn bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.encode_utf16().count() <= max && !value.chars().any(char::is_control)
}
