use axum::{
    Json,
    response::{IntoResponse, Response},
};
use http::{
    HeaderMap, HeaderValue, StatusCode,
    header::{CACHE_CONTROL, ORIGIN, RETRY_AFTER},
};
use serde::Serialize;

use super::{PublicUrl, SessionId, SessionIdentity, constants::UNAVAILABLE_RETRY_AFTER_SECS};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionView {
    issuer: String,
    subject: String,
    display_name: Option<String>,
    expires_at_ms: u64,
    session_tag: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    managed_by_proxy: bool,
}

pub(super) fn session_response(id: &SessionId, identity: SessionIdentity, managed_by_proxy: bool) -> Response {
    no_store(
        Json(SessionView {
            session_tag: id.tag(),
            issuer: identity.issuer,
            subject: identity.subject,
            display_name: identity.display_name,
            expires_at_ms: identity.expires_at_ms,
            managed_by_proxy,
        })
        .into_response(),
    )
}

pub(super) fn unavailable() -> Response {
    let mut response = no_store(StatusCode::SERVICE_UNAVAILABLE.into_response());
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static(UNAVAILABLE_RETRY_AFTER_SECS));
    response
}

pub(super) fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) fn same_origin(headers: &HeaderMap, public_url: &PublicUrl) -> bool {
    let mut origins = headers.get_all(ORIGIN).iter();
    matches!((origins.next(), origins.next()), (Some(origin), None) if origin.as_bytes() == public_url.origin().as_bytes())
}
