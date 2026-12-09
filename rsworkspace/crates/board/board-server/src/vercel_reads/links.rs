use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use http::HeaderMap;
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::{ReadError, Reads, authenticate_scoped};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkedQuery {
    url: String,
}

pub(super) async fn linked(
    State(reads): State<Arc<Reads>>,
    query: Result<Query<LinkedQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Json<Value>, ReadError> {
    authenticate_scoped(&reads, headers).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let url = Url::parse(&query.url).map_err(|_| ReadError::INVALID_QUERY)?;
    if query.url.is_empty() || query.url.len() > 4000 || !matches!(url.scheme(), "http" | "https") {
        return Err(ReadError::INVALID_QUERY);
    }
    // Resolving an external URL needs the SDK provider's locate callback. The
    // direct native mount has no provider, so it can only report an unknown link.
    Err(ReadError::MISSING)
}
