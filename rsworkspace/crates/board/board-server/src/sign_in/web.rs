use axum::{
    Json,
    response::{IntoResponse, Response},
};
use http::{
    HeaderMap, HeaderValue,
    header::{CACHE_CONTROL, ORIGIN},
};
use serde::Serialize;

use super::{PublicUrl, SessionId, SessionIdentity};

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
