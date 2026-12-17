use std::time::Duration;

use http::{HeaderMap, HeaderValue, header::COOKIE};

use super::constants::{SESSION_COOKIE, SESSION_TAG_HEADER, TRANSACTION_COOKIE};
use super::secrets::{OAuthState, SessionId};

/// The first value of the named cookie across every `Cookie` header.
pub(crate) fn read<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

pub(crate) fn has_session(headers: &HeaderMap) -> bool {
    read(headers, SESSION_COOKIE).is_some()
}

/// The browser session id, if the request carries a well-formed one.
pub fn session_id(headers: &HeaderMap) -> Option<SessionId> {
    read(headers, SESSION_COOKIE).and_then(SessionId::parse)
}

/// False when the page says it acts for a session other than the one its cookie now carries.
/// A request without the tag is not a page acting on a displayed identity, so it passes.
pub fn session_tag_matches(headers: &HeaderMap, session: &SessionId) -> bool {
    headers
        .get(SESSION_TAG_HEADER)
        .is_none_or(|tag| tag.as_bytes() == session.tag().as_bytes())
}

/// A `__Host-` cookie: Secure, host-only, Path=/, and out of reach of page scripts.
pub(crate) fn set(name: &str, value: &str, max_age: Duration) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={}",
        max_age.as_secs()
    ))
    .ok()
}

pub(crate) fn clear(name: &str) -> HeaderValue {
    match HeaderValue::from_str(&format!("{name}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0")) {
        Ok(value) => value,
        Err(_) => HeaderValue::from_static("__Host-invalid=; Path=/; Secure; HttpOnly; Max-Age=0"),
    }
}

/// The binding cookie of one transaction. The tag is a digest of the state, never the state itself.
pub(crate) fn transaction_name(state: &OAuthState) -> String {
    format!("{TRANSACTION_COOKIE}-{}", state.cookie_tag())
}
