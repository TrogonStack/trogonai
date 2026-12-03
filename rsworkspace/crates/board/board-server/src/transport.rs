use std::{convert::Infallible, pin::Pin, sync::Arc};

use axum::{
    Json,
    body::Body,
    extract::{OriginalUri, State},
    response::{IntoResponse, Response},
    routing::any,
};
use board_client::board::v1::{self as api, BoardService, BoardServiceExt};
use buffa::{Message, view::HasMessageView};
use bytes::Bytes;
use connectrpc::{ConnectError, ErrorCode, RequestContext, ServiceRequest, ServiceStream};
use futures_util::{Stream, StreamExt};
use http::{HeaderMap, Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::Gateway;

struct Route {
    path: &'static str,
    verb: &'static str,
    method: &'static str,
    query: &'static [(&'static str, QueryKind)],
}
enum QueryKind {
    String,
    Boolean,
    RepeatedString,
}
enum Input {
    Json(Value),
    Protobuf(Bytes),
}
#[derive(Clone, Copy)]
enum Format {
    Json,
    Protobuf,
}
enum Output {
    Unary(Bytes),
    Stream(Pin<Box<dyn Stream<Item = Result<Bytes, ConnectError>> + Send>>),
}

fn invalid() -> ConnectError {
    ConnectError::new(ErrorCode::InvalidArgument, "invalid Board request")
}

impl Input {
    fn encode<M: Message + DeserializeOwned>(self) -> Result<Bytes, ConnectError> {
        match self {
            Self::Json(value) => Ok(serde_json::from_value::<M>(value)
                .map_err(|_| invalid())?
                .encode_to_vec()
                .into()),
            Self::Protobuf(bytes) => Ok(bytes),
        }
    }
}
fn bytes<M: Message + Serialize>(value: M, format: Format) -> Result<Bytes, ConnectError> {
    Ok(match format {
        Format::Json => serde_json::to_vec(&value)
            .map_err(|_| ConnectError::new(ErrorCode::Internal, "response encoding failed"))?
            .into(),
        Format::Protobuf => value.encode_to_vec().into(),
    })
}
fn unary_result<M: Message + Serialize>(value: M, format: Format) -> Result<Output, ConnectError> {
    Ok(Output::Unary(bytes(value, format)?))
}
fn stream_result<M: Message + Serialize + Send + 'static>(
    value: ServiceStream<M>,
    format: Format,
) -> Result<Output, ConnectError> {
    Ok(Output::Stream(Box::pin(value.map(move |item| bytes(item?, format)))))
}
include!(concat!(env!("OUT_DIR"), "/routes.rs"));

impl Route {
    fn params(&self, path: &str) -> Option<serde_json::Map<String, Value>> {
        let mut params = serde_json::Map::new();
        let mut given = path.split('/');
        for expected in self.path.split('/') {
            let segment = given.next()?;
            if let Some(rest) = expected.strip_prefix('{') {
                let (key, suffix) = rest.split_once('}')?;
                let raw = segment.strip_suffix(suffix)?;
                if raw.is_empty() {
                    return None;
                }
                let value = percent_encoding::percent_decode_str(raw).decode_utf8().ok()?;
                params.insert(key.to_string(), Value::String(value.into_owned()));
            } else if expected != segment {
                return None;
            }
        }
        given.next().is_none().then_some(params)
    }
}

pub(crate) fn failure(error: ConnectError) -> Response {
    (
        error.http_status(),
        Json(json!({"code":error.code.as_str(),"message":error.message})),
    )
        .into_response()
}

async fn download_attachment(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path((board, issue, number)): axum::extract::Path<(String, String, u32)>,
    headers: HeaderMap,
) -> Response {
    let ctx = RequestContext::new(headers);
    let caller = match gateway.caller(&ctx, &board).await {
        Ok(caller) => caller,
        Err(e) => return failure(e),
    };
    let file = match Box::pin(gateway.store.get_issue_attachment(&board, &caller, &issue, number)).await {
        Ok(file) => file,
        Err(e) => return failure(crate::rpc::service_error(e)),
    };
    let encoded = percent_encoding::utf8_percent_encode(&file.name, percent_encoding::NON_ALPHANUMERIC);
    (
        [
            (
                "content-disposition",
                format!("attachment; filename=\"attachment\"; filename*=UTF-8''{encoded}"),
            ),
            ("content-type", "application/octet-stream".into()),
            ("x-content-type-options", "nosniff".into()),
            ("content-security-policy", "sandbox; default-src 'none'".into()),
            ("cache-control", "private, no-store".into()),
        ],
        file.content,
    )
        .into_response()
}

async fn rest(
    State(gateway): State<Arc<Gateway>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some((route, mut params)) = ROUTES
        .iter()
        .filter(|r| r.verb == method.as_str())
        .find_map(|r| r.params(uri.path()).map(|p| (r, p)))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        let Some((_, kind)) = route.query.iter().find(|(name, _)| *name == key) else {
            return failure(invalid());
        };
        let value = match kind {
            QueryKind::Boolean => {
                let Ok(value) = value.parse::<bool>() else {
                    return failure(invalid());
                };
                Value::Bool(value)
            }
            QueryKind::String => Value::String(value.into_owned()),
            QueryKind::RepeatedString => {
                let values = params
                    .entry(key.into_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                let Value::Array(values) = values else {
                    return failure(invalid());
                };
                values.push(Value::String(value.into_owned()));
                continue;
            }
        };
        if params.insert(key.into_owned(), value).is_some() {
            return failure(invalid());
        }
    }
    if !body.is_empty() {
        if method == Method::GET {
            return failure(invalid());
        }
        let Ok(Value::Object(fields)) = serde_json::from_slice(&body) else {
            return failure(invalid());
        };
        for (key, v) in fields {
            if params.insert(key, v).is_some() {
                return failure(invalid());
            }
        }
    }
    let ctx = RequestContext::new(headers);
    if route.method == "GetIssue"
        && let (Some(board), Some(id)) = (
            params
                .get("board_id")
                .or_else(|| params.get("boardId"))
                .and_then(Value::as_str),
            params
                .get("issue_id")
                .or_else(|| params.get("issueId"))
                .and_then(Value::as_str),
        )
    {
        match gateway.canonical_issue(&ctx, board, id).await {
            Ok(at) if at.board != board || id.parse::<u64>().is_ok_and(|n| n != at.number) => {
                return (
                    StatusCode::TEMPORARY_REDIRECT,
                    [
                        (
                            http::header::LOCATION,
                            format!("/v1/boards/{}/issues/{}", at.board, at.number),
                        ),
                        (http::header::CACHE_CONTROL, "private, no-store".into()),
                    ],
                )
                    .into_response();
            }
            Err(e) => return failure(e),
            _ => {}
        }
    }
    match dispatch(
        &gateway,
        route.method,
        ctx,
        Input::Json(Value::Object(params)),
        Format::Json,
    )
    .await
    {
        Err(e) => failure(e),
        Ok(Output::Unary(data)) => ([("content-type", "application/json")], data).into_response(),
        Ok(Output::Stream(stream)) => {
            let lines = stream.map(|item| {
                let mut line = match item {
                    Ok(value) => value.to_vec(),
                    Err(e) => json!({"error":{"code":e.code.as_str(),"message":e.message}})
                        .to_string()
                        .into_bytes(),
                };
                line.push(b'\n');
                Ok::<_, Infallible>(Bytes::from(line))
            });
            ([("content-type", "application/x-ndjson")], Body::from_stream(lines)).into_response()
        }
    }
}

impl Gateway {
    pub fn router(&self) -> axum::Router {
        let gateway = Arc::new(self.clone());
        let rpc = gateway.clone().register(connectrpc::Router::new());
        axum::Router::new()
            .merge(crate::vercel_reads::native_attachment_routes())
            .merge(crate::preview::routes())
            .route(
                "/board",
                axum::routing::get(async || axum::response::Html(include_str!("../web/index.html"))),
            )
            .route(
                "/board/inspect",
                axum::routing::get(async || axum::response::Html(include_str!("../web/inspector.html"))),
            )
            .route(
                "/v1/boards/{board}/threads/{thread}/external",
                axum::routing::get(crate::inspector_sync::read),
            )
            .route(
                "/board/inspect.css",
                axum::routing::get(async || ([("content-type", "text/css")], include_str!("../web/inspector.css"))),
            )
            .route(
                "/board/inspect.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/inspector.js"),
                    )
                }),
            )
            .route(
                "/board/inspect-emojis.js",
                axum::routing::get(async || {
                    let catalog = json!(board_domain::emoji::catalog().collect::<Vec<_>>());
                    (
                        [("content-type", "text/javascript")],
                        format!("export const reactionCatalog = {catalog};"),
                    )
                }),
            )
            .route(
                "/board.css",
                axum::routing::get(async || ([("content-type", "text/css")], include_str!("../web/board.css"))),
            )
            .route(
                "/board.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/board.js"))),
            )
            .route(
                "/issue-metadata.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/issue-metadata.js"),
                    )
                }),
            )
            .route(
                "/hierarchy.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/hierarchy.js"),
                    )
                }),
            )
            .route(
                "/swimlanes.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/swimlanes.js"),
                    )
                }),
            )
            .route(
                "/tenant-fields.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/tenant-fields.js"),
                    )
                }),
            )
            .route(
                "/suggestions.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/suggestions.js"),
                    )
                }),
            )
            .route(
                "/clone.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/clone.js"))),
            )
            .route(
                "/transfer.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/transfer.js"),
                    )
                }),
            )
            .route(
                "/dashboard.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/dashboard.js"),
                    )
                }),
            )
            .route(
                "/forms.js",
                axum::routing::get(async || ([("content-type", "text/javascript")], include_str!("../web/forms.js"))),
            )
            .route(
                "/markdown.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/markdown.js"),
                    )
                }),
            )
            .route(
                "/artifacts.js",
                axum::routing::get(async || {
                    (
                        [("content-type", "text/javascript")],
                        include_str!("../web/artifacts.js"),
                    )
                }),
            )
            .route(
                "/v1/boards/{board}/issues/{issue}/attachments/{number}/download",
                axum::routing::get(download_attachment),
            )
            .route("/v1/{*rest}", any(rest))
            .with_state(gateway)
            .fallback_service(rpc.into_axum_service())
    }
}

use async_nats::service::{Request as NatsRequest, ServiceExt};
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use trogonai_proto::{google::rpc::Status, nats::micro::v1alpha1::ServiceOptions};

struct MicroCall<'a> {
    gateway: &'a Gateway,
    method: &'static str,
    request: &'a NatsRequest,
}

fn fault(error: ConnectError) -> ServiceFault {
    ServiceFault::new(Status {
        code: error.code.grpc_code() as i32,
        message: error.message.unwrap_or_default(),
        details: vec![],
    })
    .unwrap_or_else(|_| ServiceFault::internal("internal service error"))
}

impl EndpointHandler for MicroCall<'_> {
    fn handle<'a>(
        &'a self,
        payload: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            let mut metadata = HeaderMap::new();
            for name in ["authorization", "board-profile", "board-watcher", "idempotency-key"] {
                if let Some(v) = self
                    .request
                    .message
                    .headers
                    .as_ref()
                    .and_then(|h| {
                        h.iter()
                            .find(|(k, _)| AsRef::<str>::as_ref(k).eq_ignore_ascii_case(name))
                    })
                    .and_then(|(_, values)| values.first())
                {
                    metadata.insert(
                        name,
                        http::HeaderValue::from_str(v.as_str())
                            .map_err(|_| ServiceFault::invalid_argument("invalid credential metadata"))?,
                    );
                }
            }
            let (input, format) = match encoding {
                ContentType::Protobuf => (Input::Protobuf(Bytes::copy_from_slice(payload)), Format::Protobuf),
                ContentType::Json => (
                    Input::Json(
                        serde_json::from_slice(payload)
                            .map_err(|_| ServiceFault::invalid_argument("invalid JSON request"))?,
                    ),
                    Format::Json,
                ),
            };
            match dispatch(self.gateway, self.method, RequestContext::new(metadata), input, format)
                .await
                .map_err(fault)?
            {
                Output::Unary(data) => Ok(data.to_vec()),
                Output::Stream(mut events) => {
                    // Core NATS has no client cancellation signal on a reply inbox.
                    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                    while let Ok(Some(event)) = tokio::time::timeout_at(until, events.next()).await {
                        let mut headers = async_nats::HeaderMap::new();
                        headers.insert("Content-Type", encoding.header_value());
                        self.request
                            .respond_with_headers(Ok(event.map_err(fault)?), headers)
                            .await
                            .map_err(|_| ServiceFault::internal("stream reply failed"))?;
                    }
                    Ok(vec![])
                }
            }
        })
    }
}

impl Gateway {
    pub async fn micro(&self, client: &async_nats::Client) -> anyhow::Result<async_nats::service::Service> {
        let service = client
            .service_builder()
            .description("Board coordination API")
            .start("BoardService", env!("CARGO_PKG_VERSION"))
            .await
            .map_err(anyhow::Error::from_boxed)?;
        let group = service.group("board.v1");
        let mut endpoints = Vec::new();
        let methods: std::collections::BTreeSet<_> = ROUTES.iter().map(|route| route.method).collect();
        for method in methods {
            let endpoint = group.endpoint(method).await.map_err(anyhow::Error::from_boxed)?;
            endpoints.push((method, endpoint));
        }
        for (method, endpoint) in endpoints {
            let gateway = self.clone();
            tokio::spawn(async move {
                endpoint
                    .for_each_concurrent(32, |request| {
                        let gateway = &gateway;
                        async move {
                            if !request
                                .message
                                .reply
                                .as_ref()
                                .is_some_and(|s| s.as_str().starts_with("_INBOX."))
                            {
                                return;
                            }
                            let handler = MicroCall {
                                gateway,
                                method,
                                request: &request,
                            };
                            match grpc_nats_micro::answer(
                                request.message.headers.as_ref(),
                                &request.message.payload,
                                &ServiceOptions::default(),
                                &handler,
                            )
                            .await
                            {
                                Ok(mut reply) => {
                                    if method == "Tail" {
                                        reply.headers.insert("Board-Stream-End", "true");
                                    }
                                    if let Err(error) =
                                        request.respond_with_headers(Ok(reply.body), reply.headers).await
                                    {
                                        tracing::warn!(%error,method,"NATS reply failed");
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(%error,method,"NATS reply encoding failed")
                                }
                            }
                        }
                    })
                    .await;
            });
        }
        Ok(service)
    }
}
