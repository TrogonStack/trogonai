use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header, uri::PathAndQuery};
use futures::StreamExt;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use trogon_sandbox_contract::{GuestPreviewRequest, GuestPreviewResponse, LeaseError, Port, PreviewHttpResult};

use crate::{AgentState, ApplicationPorts, MAX_APPLICATION_PORTS, reserved_application_port};

fn reserved(state: &AgentState, port: Port) -> bool {
    reserved_application_port(port) || state.reserved_ports.contains(&port.get())
}

pub(crate) async fn declare(State(state): State<Arc<AgentState>>, Json(request): Json<ApplicationPorts>) -> StatusCode {
    if request.ports.len() > usize::from(MAX_APPLICATION_PORTS)
        || request.ports.iter().any(|port| reserved(&state, *port))
    {
        return StatusCode::BAD_REQUEST;
    }
    if state
        .binding
        .declare_application_ports(&request.lease_id, request.ports)
        .await
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CONFLICT
    }
}

pub(crate) async fn preview(
    State(state): State<Arc<AgentState>>,
    Json(request): Json<GuestPreviewRequest>,
) -> Json<PreviewHttpResult> {
    if reserved(&state, request.port)
        || !state
            .binding
            .has_application_port(&request.lease_id, request.port)
            .await
    {
        return Json(PreviewHttpResult::PortNotExposed);
    }
    if !request.fits() {
        return Json(PreviewHttpResult::TooLarge);
    }
    let Ok(_slot) = state.application_slots.try_acquire() else {
        return Json(PreviewHttpResult::Unavailable);
    };
    let result = tokio::time::timeout(Duration::from_secs(15), exchange(request)).await;
    Json(match result {
        Ok(Ok(response)) => PreviewHttpResult::Completed(response),
        Ok(Err(outcome)) => outcome,
        Err(_) => PreviewHttpResult::Unavailable,
    })
}

fn invalid() -> PreviewHttpResult {
    PreviewHttpResult::Denied(LeaseError::InvalidSpec {
        reason: "invalid preview HTTP request".to_owned(),
    })
}

fn allowed_header(name: &HeaderName, headers: &HeaderMap) -> bool {
    !matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "http2-settings"
            | "host"
            | "content-length"
            | "expect"
            | "forwarded"
            | "x-api-key"
    ) && !name.as_str().starts_with("x-forwarded-")
        && !name.as_str().starts_with("x-sandbox-")
        && !headers
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|h| h.split(','))
            .any(|token| name.as_str().eq_ignore_ascii_case(token.trim()))
}

async fn exchange(request: GuestPreviewRequest) -> Result<GuestPreviewResponse, PreviewHttpResult> {
    let method = Method::from_bytes(request.method.as_bytes()).map_err(|_| invalid())?;
    if !matches!(
        method,
        Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::PATCH | Method::DELETE | Method::OPTIONS
    ) {
        return Err(invalid());
    }
    let target = &request.path_and_query;
    if !target.starts_with('/') || target.starts_with("//") || target.contains(['\\', '#']) {
        return Err(invalid());
    }
    let path: PathAndQuery = target.parse().map_err(|_| invalid())?;
    if !GuestPreviewRequest::allows_application_path(path.path()) {
        return Err(invalid());
    }
    let mut headers = HeaderMap::new();
    for (name, value) in request.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        let value = HeaderValue::from_str(&value).map_err(|_| invalid())?;
        headers.append(name, value);
    }
    if headers.contains_key(header::UPGRADE) {
        return Err(invalid());
    }
    let mut outgoing = Request::builder()
        .method(method)
        .uri(path.as_str())
        .header(header::HOST, format!("127.0.0.1:{}", request.port));
    for (name, value) in &headers {
        if allowed_header(name, &headers) {
            outgoing = outgoing.header(name, value);
        }
    }
    let outgoing = outgoing.body(Body::from(request.body)).map_err(|_| invalid())?;
    let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, request.port.get()))
        .await
        .map_err(|_| PreviewHttpResult::Unavailable)?;
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_headers(GuestPreviewRequest::MAX_HEADERS)
        .max_buf_size(GuestPreviewRequest::MAX_HEADER_BYTES + 1024)
        .handshake(TokioIo::new(socket))
        .await
        .map_err(|_| PreviewHttpResult::Unavailable)?;
    // Dropping the request, including on timeout, closes its single-use connection.
    let mut driver = tokio::task::JoinSet::new();
    driver.spawn(connection);
    let response = sender
        .send_request(outgoing)
        .await
        .map_err(|_| PreviewHttpResult::Unavailable)?;
    if response.status().is_informational() {
        return Err(PreviewHttpResult::Unavailable);
    }
    let status = response.status().as_u16();
    let mut headers = Vec::new();
    for (name, value) in response.headers() {
        if allowed_header(name, response.headers()) {
            headers.push((
                name.to_string(),
                value.to_str().map_err(|_| PreviewHttpResult::Unavailable)?.to_owned(),
            ));
        }
    }
    if !GuestPreviewRequest::headers_fit(&headers) {
        return Err(PreviewHttpResult::TooLarge);
    }
    let mut body = Vec::new();
    let mut chunks = Body::new(response.into_body()).into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| PreviewHttpResult::Unavailable)?;
        if chunk.len() > GuestPreviewRequest::MAX_BODY_BYTES - body.len() {
            return Err(PreviewHttpResult::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(GuestPreviewResponse { status, headers, body })
}
