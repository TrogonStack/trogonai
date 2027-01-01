use crate::wire_error::{ErrorEnvelope, WireError};
use std::{pin::Pin, sync::Arc};

use axum::{
    body::Body,
    extract::{OriginalUri, State},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD_PAD_INDIFFERENT};
use board_client::trogonai::board::v1alpha1::{self as api, BoardService};
use buffa::{Message, view::HasMessageView};
use bytes::Bytes;
use connectrpc::{ConnectError, ErrorCode, RequestContext, ServiceRequest, ServiceStream};
use futures_util::{Stream, StreamExt};
use http::{HeaderMap, Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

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

type RouteHandler =
    fn(&Gateway, RequestContext, Input, Format) -> futures_util::future::BoxFuture<'_, Result<Output, ConnectError>>;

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

pub(crate) use crate::wire_error::failure;

pub(crate) async fn download_attachment(
    State(gateway): State<Arc<Gateway>>,
    axum::extract::Path((board, issue, number)): axum::extract::Path<(String, String, u32)>,
    headers: HeaderMap,
) -> Response {
    let gateway = match gateway.for_board(&board).await {
        Ok(scoped) => scoped,
        Err(error) => return failure(error),
    };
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

pub(crate) async fn rest(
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
                            format!("/v1alpha1/boards/{}/issues/{}", at.board, at.number),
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
                    Err(error) => serde_json::to_vec(&ErrorEnvelope {
                        error: WireError {
                            code: error.code.as_str(),
                            message: error.message.as_deref(),
                        },
                    })?,
                };
                line.push(b'\n');
                Ok::<_, serde_json::Error>(Bytes::from(line))
            });
            ([("content-type", "application/x-ndjson")], Body::from_stream(lines)).into_response()
        }
    }
}

use async_nats::service::{Request as NatsRequest, ServiceExt};
use grpc_nats_micro::{ContentType, EndpointHandler, ServiceFault};
use trogonai_base_proto::{google::rpc::Status, trogon::nats::micro::v1alpha1::ServiceOptions};

struct MicroCall<'a> {
    gateway: &'a Gateway,
    method: &'static str,
    request: &'a NatsRequest,
}

#[cfg(test)]
mod fault_tests;

fn status_detail(detail: connectrpc::ErrorDetail) -> Option<buffa_types::google::protobuf::Any> {
    let Ok(value) = STANDARD_PAD_INDIFFERENT.decode(detail.value.unwrap_or_default()) else {
        tracing::warn!("invalid base64 in Board error detail");
        return None;
    };
    let type_url = if detail.type_url.contains('/') {
        detail.type_url
    } else {
        format!("type.googleapis.com/{}", detail.type_url)
    };
    Some(buffa_types::google::protobuf::Any {
        type_url,
        value: value.into(),
        ..Default::default()
    })
}

fn fault(error: ConnectError) -> ServiceFault {
    ServiceFault::new(Status {
        code: error.code.grpc_code() as i32,
        message: error.message.unwrap_or_default(),
        details: error.details.into_iter().filter_map(status_detail).collect(),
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
            for name in [
                "authorization",
                crate::trusted_proxy::SESSION_TAG_HEADER,
                "board-profile",
                "board-watcher",
                "idempotency-key",
            ] {
                // Preserve duplicate values so the trusted proxy can reject ambiguous session tags.
                for value in self
                    .request
                    .message
                    .headers
                    .iter()
                    .flat_map(|headers| headers.iter())
                    .filter(|(key, _)| AsRef::<str>::as_ref(key).eq_ignore_ascii_case(name))
                    .flat_map(|(_, values)| values)
                {
                    metadata.append(
                        name,
                        http::HeaderValue::from_str(value.as_str())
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

#[cfg(test)]
mod stream_tests;

fn mark_stream_end(method: &str, headers: &mut async_nats::HeaderMap) {
    if method == "Tail" {
        headers.insert("Board-Stream-End", "true");
        if headers.get(grpc_nats_micro::constants::HEADER_ERROR_CODE).is_none() {
            headers.insert("grpc-status", "0");
        }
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
        let group = service.group("trogonai.board.v1alpha1");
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
                                    mark_stream_end(method, &mut reply.headers);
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
