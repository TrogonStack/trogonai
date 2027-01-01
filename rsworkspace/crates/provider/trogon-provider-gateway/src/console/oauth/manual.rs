use axum::response::{IntoResponse, Response};
use trogon_connector_control::authorization_attempts::callback_gateway::CallbackQuery;

use super::{
    Arc, AuthenticationError, HeaderMap, ProviderConsole, Request, State, StatusCode, finish_callback, header, to_bytes,
};

fn plain_text(headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let Some(value) = types.next().and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let mut parts = value.split(';').map(str::trim);
    types.next().is_none()
        && parts.next().is_some_and(|s| s.eq_ignore_ascii_case("text/plain"))
        && parts.next().is_none_or(|s| s.eq_ignore_ascii_case("charset=utf-8"))
        && parts.next().is_none()
}

fn query<'a>(body: &'a [u8], redirect: &str) -> Option<&'a str> {
    let (base, raw) = std::str::from_utf8(body).ok()?.split_once('?')?;
    if base != redirect
        || !base.starts_with("https://")
        || raw.contains('#')
        || !raw.bytes().all(|b| b.is_ascii_graphic())
    {
        return None;
    }
    if raw
        .split('%')
        .skip(1)
        .any(|s| !s.get(..2).is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit())))
    {
        return None;
    }
    let parsed = CallbackQuery::parse(raw).ok()?;
    if parsed.code.is_none() && parsed.provider_error.is_none() {
        return None;
    }
    for field in [
        Some(parsed.state),
        parsed.code,
        parsed.provider_error,
        parsed.response_issuer,
    ]
    .into_iter()
    .flatten()
    {
        if field.contains('\u{fffd}') || field.chars().any(char::is_control) {
            return None;
        }
    }
    Some(raw)
}

pub(in crate::console) async fn manual_callback(
    State(app): State<Arc<ProviderConsole>>,
    request: Request,
) -> axum::response::Result<Response> {
    let (parts, body) = request.into_parts();
    let neutral = StatusCode::BAD_REQUEST;
    if !app.auth.admits_origin(&parts.headers, &app.origin)
        || parts.uri.query().is_some()
        || !plain_text(&parts.headers)
    {
        return Err(neutral.into());
    }
    let session = app
        .auth
        .authenticate(&parts.headers)
        .await
        .map_err(AuthenticationError::callback_response)?;
    let redirect = &app.oauth.as_ref().ok_or(neutral)?.redirect;
    let bytes = to_bytes(body, 16 * 1024).await.map_err(|_| neutral)?;
    let raw = query(&bytes, redirect).ok_or(neutral)?;
    let mut response = finish_callback(&app, &parts.headers, Some(raw.to_owned()), &session)
        .await?
        .into_response();
    *response.status_mut() = StatusCode::NO_CONTENT;
    Ok(response)
}

#[cfg(test)]
mod tests;
