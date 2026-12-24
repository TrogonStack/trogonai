//! Personal Claude CLI transport. Each request uses only the credential the
//! CLI supplied for that request. There is no account store or upstream selector.
mod constants;
mod headers;

#[cfg(test)]
mod tests;

use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{head, post},
};
use futures_util::StreamExt as _;
use reqwest::Client;
use tokio::{io::AsyncWriteExt as _, sync::Semaphore};

use crate::server;
use constants::{BODY_TIMEOUT, CONNECT_TIMEOUT, COUNT, MAX_BODY, MAX_IN_FLIGHT, MESSAGES, ORIGIN, READ_TIMEOUT};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ClaudeError {
    #[error("could not initialize Claude CLI transport")]
    Transport,
    #[error(transparent)]
    Server(#[from] server::ServerError),
}

#[derive(Clone)]
struct Relay {
    client: Client,
    authority: String,
    capacity: Arc<Semaphore>,
}

fn transport() -> reqwest::ClientBuilder {
    Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .no_brotli()
        .no_deflate()
        .no_gzip()
        .no_zstd()
}

pub(crate) async fn run(port: NonZeroU16) -> Result<(), ClaudeError> {
    trogon_std::tls::install_default_crypto_provider();
    let client = transport().build().map_err(|_| ClaudeError::Transport)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
    let listener = server::bind(address).await?;
    tokio::io::stderr()
        .write_all(format!("Claude CLI endpoint listening at http://{address}\n").as_bytes())
        .await
        .map_err(|_| ClaudeError::Transport)?;
    axum::serve(listener, router(client, port.get()))
        .with_graceful_shutdown(trogon_std::signal::shutdown_signal())
        .await
        .map_err(server::ServerError::Serve)?;
    Ok(())
}

fn router(client: Client, port: u16) -> Router {
    Router::new()
        .route(MESSAGES, post(forward))
        .route(COUNT, post(forward))
        .route("/api/hello", head(|| async { StatusCode::NO_CONTENT }))
        .with_state(Relay {
            client,
            authority: format!("127.0.0.1:{port}"),
            capacity: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        })
}

fn destination(uri: &Uri) -> Result<String, StatusCode> {
    if uri.authority().is_some()
        || uri.scheme().is_some()
        || !matches!(uri.path(), MESSAGES | COUNT)
        || !matches!(uri.query(), None | Some("beta=true"))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(format!("{ORIGIN}{uri}"))
}

fn unconfirmed(status: StatusCode) -> Response {
    (status, [("x-should-retry", "false"), ("cache-control", "no-store")]).into_response()
}

async fn forward(State(relay): State<Relay>, request: Request) -> Result<Response, StatusCode> {
    let (parts, body) = request.into_parts();
    let url = destination(&parts.uri)?;
    let headers = headers::request(&parts.headers, &relay.authority)?;
    let permit = relay
        .capacity
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let bytes = tokio::time::timeout(BODY_TIMEOUT, to_bytes(body, MAX_BODY))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    if bytes.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let upstream = match relay.client.post(url).headers(headers).body(bytes).send().await {
        Ok(reply) if !reply.status().is_redirection() => reply,
        Err(error) if error.is_timeout() => return Ok(unconfirmed(StatusCode::GATEWAY_TIMEOUT)),
        _ => return Ok(unconfirmed(StatusCode::BAD_GATEWAY)),
    };
    let status = upstream.status();
    let headers = headers::response(upstream.headers());
    // Hold the permit until the consumer finishes or drops the stream, including SSE pings.
    let stream = upstream.bytes_stream().map(move |chunk| {
        let _keep_alive = &permit;
        chunk.map_err(|_| std::io::Error::other("Claude response interrupted"))
    });
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    Ok(response)
}
