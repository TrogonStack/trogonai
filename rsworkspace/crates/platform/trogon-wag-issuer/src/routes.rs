use std::{sync::Arc, time::SystemTime};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use trogon_key_management::{ReadVerificationKeys, SignJws};

use crate::{
    GrantPolicy, WagIssuer,
    constants::{DISCOVERY_PATH, KEY_SET_PATH},
    issuer::cache_control,
};

/// `GET` routes for one issuer's discovery document and key set, relative to
/// the issuer URL. Nest it at the issuer URL's path, one router per tenant's
/// issuer.
///
/// Every key set request reads custody; put an HTTP cache in front, which
/// the `Cache-Control` header allows for [`KEY_SET_MAX_AGE`](crate::constants::KEY_SET_MAX_AGE).
/// When custody cannot answer, the key set is a `503` that no cache keeps,
/// so receivers retry rather than cache an empty or stale set.
pub fn router<K, P>(issuer: Arc<WagIssuer<K, P>>) -> Router
where
    K: SignJws + ReadVerificationKeys<Error = <K as SignJws>::Error> + Send + Sync + 'static,
    <K as SignJws>::Error: Send,
    P: GrantPolicy + 'static,
{
    Router::new()
        .route(&format!("/{DISCOVERY_PATH}"), get(discovery::<K, P>))
        .route(&format!("/{KEY_SET_PATH}"), get(key_set::<K, P>))
        .with_state(issuer)
}

async fn discovery<K, P>(State(issuer): State<Arc<WagIssuer<K, P>>>) -> Response
where
    K: SignJws + ReadVerificationKeys<Error = <K as SignJws>::Error>,
    P: GrantPolicy,
{
    cacheable(Json(issuer.discovery()))
}

async fn key_set<K, P>(State(issuer): State<Arc<WagIssuer<K, P>>>) -> Response
where
    K: SignJws + ReadVerificationKeys<Error = <K as SignJws>::Error>,
    P: GrantPolicy,
{
    match issuer.documents(SystemTime::now()).await {
        Ok(documents) => cacheable(Json(documents.key_set)),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        )
            .into_response(),
    }
}

fn cacheable(body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    if let Ok(value) = HeaderValue::from_str(&cache_control()) {
        response.headers_mut().insert(header::CACHE_CONTROL, value);
    }
    response
}
