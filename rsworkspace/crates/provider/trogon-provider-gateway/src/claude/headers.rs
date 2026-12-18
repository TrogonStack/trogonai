use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    (!first.is_empty() && values.next().is_none()).then_some(first)
}

pub(super) fn request(headers: &HeaderMap, authority: &str) -> Result<HeaderMap, StatusCode> {
    if !single(headers, "host").is_some_and(|value| value == authority)
        || headers.contains_key(header::ORIGIN)
        || headers.keys().any(|name| name.as_str().starts_with("sec-fetch-"))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if headers.contains_key("x-api-key") || single(headers, "authorization").is_none() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !single(headers, "content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        || headers.contains_key(header::CONTENT_ENCODING)
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if single(headers, "anthropic-version").is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if matches!(
            name.as_str(),
            "authorization"
                | "anthropic-version"
                | "anthropic-beta"
                | "accept"
                | "content-type"
                | "user-agent"
                | "x-app"
                | "x-client-request-id"
                | "x-claude-code-session-id"
                | "x-claude-code-agent-id"
                | "x-claude-code-parent-agent-id"
        ) || name.as_str().starts_with("x-stainless-")
        {
            let mut field = value.clone();
            if name == header::AUTHORIZATION {
                field.set_sensitive(true);
            }
            out.append(name.clone(), field);
        }
    }
    out.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    Ok(out)
}

pub(super) fn response(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if matches!(
            name.as_str(),
            "content-type"
                | "content-encoding"
                | "retry-after"
                | "x-should-retry"
                | "request-id"
                | "x-request-id"
                | "anthropic-version"
                | "anthropic-organization-id"
        ) || name.as_str().starts_with("anthropic-ratelimit-")
        {
            out.append(name.clone(), value.clone());
        }
    }
    out
}
