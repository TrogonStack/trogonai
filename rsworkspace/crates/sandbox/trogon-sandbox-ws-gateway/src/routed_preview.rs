use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use trogon_sandbox_client::ClientError;
use trogon_sandbox_contract::{GuestPreviewRequest, LeaseId, Port, PreviewHttpResult};

use crate::constants::{API_KEY_HEADER, HOP_BY_HOP};
use crate::preview_location::preview_location;
use crate::{PreviewError, SandboxBackend, ToolContext};

pub(crate) async fn port_answers(ctx: &ToolContext, lease: &LeaseId, port: u16) -> Result<bool, ClientError> {
    let Ok(port) = Port::new(port) else { return Ok(false) };
    let probe = GuestPreviewRequest {
        lease_id: lease.clone(),
        port,
        method: "HEAD".into(),
        path_and_query: "/".into(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    Ok(
        matches!(ctx.backend.preview_http(ctx.api_key(), &probe).await?, PreviewHttpResult::Completed(response) if !(502..=504).contains(&response.status)),
    )
}

fn excluded(headers: &HeaderMap, name: &HeaderName) -> bool {
    HOP_BY_HOP.contains(&name.as_str())
        || headers
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|entry| name.as_str().eq_ignore_ascii_case(entry.trim()))
}

pub(crate) async fn forward(
    backend: &dyn SandboxBackend,
    key: &str,
    lease: &LeaseId,
    port: u16,
    prefix: &str,
    mut path_and_query: String,
    request: Request,
) -> Result<Response, PreviewError> {
    let (parts, body) = request.into_parts();
    if parts.method == Method::CONNECT || parts.method == Method::TRACE {
        return Err(PreviewError::InvalidRequest);
    }
    if let Some(query) = parts.uri.query() {
        path_and_query.push('?');
        path_and_query.push_str(query);
    }
    let mut headers = Vec::new();
    for (name, value) in &parts.headers {
        if excluded(&parts.headers, name)
            || name.as_str().eq_ignore_ascii_case(API_KEY_HEADER)
            || matches!(
                name.as_str(),
                "host" | "authorization" | "cookie" | "referer" | "content-length" | "forwarded"
            )
            || name.as_str().starts_with("x-forwarded-")
        {
            continue;
        }
        headers.push((
            name.to_string(),
            value.to_str().map_err(|_| PreviewError::InvalidRequest)?.to_owned(),
        ));
    }
    let mut req = GuestPreviewRequest {
        lease_id: lease.clone(),
        port: Port::new(port).map_err(|_| PreviewError::InvalidRequest)?,
        method: parts.method.to_string(),
        path_and_query,
        headers,
        body: Vec::new(),
    };
    if !req.fits() {
        return Err(PreviewError::TooLarge);
    }
    req.body = to_bytes(body, GuestPreviewRequest::MAX_BODY_BYTES)
        .await
        .map_err(|_| PreviewError::TooLarge)?
        .to_vec();
    let target = reqwest::Url::parse(&format!("http://127.0.0.1:{port}{}", req.path_and_query))
        .map_err(|_| PreviewError::InvalidRequest)?;
    let reply = match backend
        .preview_http(key, &req)
        .await
        .map_err(PreviewError::Resolution)?
    {
        PreviewHttpResult::Completed(response) => response,
        PreviewHttpResult::PortNotExposed => return Err(PreviewError::PortNotExposed),
        PreviewHttpResult::Unsupported => return Err(PreviewError::Unsupported),
        PreviewHttpResult::Denied(_) => return Err(PreviewError::Denied),
        PreviewHttpResult::Unavailable => return Err(PreviewError::UpstreamNotReady),
        PreviewHttpResult::TooLarge => return Err(PreviewError::TooLarge),
    };
    if reply.body.len() > GuestPreviewRequest::MAX_BODY_BYTES || !GuestPreviewRequest::headers_fit(&reply.headers) {
        return Err(PreviewError::InvalidResponse);
    }
    let status = StatusCode::from_u16(reply.status).map_err(|_| PreviewError::InvalidResponse)?;
    if status.is_informational() {
        return Err(PreviewError::InvalidResponse);
    }
    let mut response = Response::new(Body::from(reply.body));
    *response.status_mut() = status;
    let mut received = HeaderMap::new();
    for (name, value) in reply.headers {
        let name = HeaderName::try_from(name).map_err(|_| PreviewError::InvalidResponse)?;
        received.append(
            name,
            HeaderValue::try_from(value).map_err(|_| PreviewError::InvalidResponse)?,
        );
    }
    for (name, value) in &received {
        if excluded(&received, name)
            || matches!(
                name.as_str(),
                "set-cookie" | "content-length" | "clear-site-data" | "service-worker-allowed"
            )
        {
            continue;
        }
        let value = if name == header::LOCATION {
            preview_location(value, &target, "", prefix)
        } else {
            value.clone()
        };
        response.headers_mut().append(name, value);
    }
    // The gateway origin is shared by tenants. Isolate preview documents and keep the capability URL out of referrers.
    response.headers_mut().append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox allow-scripts allow-forms"),
    );
    response
        .headers_mut()
        .insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    Ok(response)
}
