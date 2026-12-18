use futures_util::{StreamExt, stream};
use reqwest::header::{HeaderMap, HeaderValue};
use trogon_connector_relay::{
    RelayFetchResponse, RelayTransport, SignedRelayRequest, TransportLimits, is_native_responses_content_type,
};
use trogonai_harness_contracts::provider::ProviderError;
use trogonai_harness_host::http::HttpError;

use super::constants::MAX_RESPONSE_BYTES;
use super::{NativeReply, RelayError};

#[derive(Clone)]
pub(super) struct OneShotHttps(reqwest::Client);

impl OneShotHttps {
    pub(super) fn new() -> Result<Self, RelayError> {
        Self::with_root(None)
    }

    pub(super) fn with_root(pem: Option<&str>) -> Result<Self, RelayError> {
        trogon_std::tls::install_default_crypto_provider();
        let builder = reqwest::Client::builder()
            .https_only(true)
            .http1_only()
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        let builder = if let Some(pem) = pem {
            let root = reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|_| RelayError::Configuration)?;
            builder.tls_built_in_root_certs(false).add_root_certificate(root)
        } else {
            builder
        };
        let client = builder.build().map_err(|_| RelayError::Configuration)?;
        Ok(Self(client))
    }
}

impl OneShotHttps {
    async fn post(&self, request: SignedRelayRequest) -> Result<reqwest::Response, RelayError> {
        let mut builder = self.0.post(request.url());
        for (name, value) in request.headers() {
            builder = builder.header(name, value);
        }
        builder
            .body(request.body().to_vec())
            .send()
            .await
            .map_err(|_| RelayError::OutcomeUnknown)
    }
}

impl RelayTransport for OneShotHttps {
    type Error = RelayError;

    async fn send(&self, request: SignedRelayRequest) -> Result<RelayFetchResponse, Self::Error> {
        let mut reply = self.post(request).await?;
        if !reply.status().is_success() || reply.content_length().is_some_and(|n| n > MAX_RESPONSE_BYTES as u64) {
            return Err(RelayError::Response);
        }
        let headers = reply
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| RelayError::OutcomeUnknown)? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err(RelayError::Response);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(RelayFetchResponse::new(reply.status().as_u16(), headers, body))
    }
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

fn confirmed(headers: &HeaderMap) -> bool {
    single(headers, "trogon-connection-response").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"upstream"))
        && !["content-encoding", "trailer", "trogon-connection-failure"]
            .iter()
            .any(|name| headers.contains_key(*name))
}

fn valid_stream_headers(headers: &HeaderMap) -> bool {
    confirmed(headers)
        && single(headers, "content-type").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"text/event-stream"))
        // Only the relay's final zero chunk confirms its journal write.
        && single(headers, "transfer-encoding").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"chunked"))
        && !headers.contains_key("content-length")
}

impl super::StreamTransport for OneShotHttps {
    async fn open_stream(&self, request: SignedRelayRequest) -> Result<super::ResponseBody, RelayError> {
        stream_body(self.post(request).await?)
    }

    async fn open_responses(&self, request: SignedRelayRequest) -> Result<NativeReply, RelayError> {
        let reply = self.post(request).await?;
        if reply.headers().contains_key("transfer-encoding") {
            return stream_body(reply).map(NativeReply::Stream);
        }
        finite_responses(reply).await
    }
}

async fn finite_responses(mut reply: reqwest::Response) -> Result<NativeReply, RelayError> {
    let status = reply.status();
    let headers = reply.headers();
    if !confirmed(headers) || headers.contains_key("transfer-encoding") {
        return Err(RelayError::Response);
    }
    let limit = match status.as_u16() {
        200 => TransportLimits::platform().max_response_content,
        400..=599 => trogon_connector_relay::MAX_NATIVE_RESPONSES_ERROR_BYTES,
        _ => return Err(RelayError::Response),
    };
    let content_type = single(headers, "content-type")
        .filter(|value| value.to_str().is_ok_and(is_native_responses_content_type))
        .ok_or(RelayError::Response)?
        .clone();
    let length = single(headers, "content-length")
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|length| *length <= limit)
        .ok_or(RelayError::Response)?;
    let mut body = Vec::with_capacity(length);
    while let Some(chunk) = reply.chunk().await.map_err(|_| RelayError::OutcomeUnknown)? {
        if chunk.len() > length - body.len() {
            return Err(RelayError::Response);
        }
        body.extend_from_slice(&chunk);
    }
    if body.len() != length {
        return Err(RelayError::OutcomeUnknown);
    }
    Ok(NativeReply::Finite {
        status,
        content_type,
        body,
    })
}

fn stream_body(reply: reqwest::Response) -> Result<super::ResponseBody, RelayError> {
    if reply.status() != reqwest::StatusCode::OK || !valid_stream_headers(reply.headers()) {
        return Err(RelayError::Response);
    }
    Ok(Box::pin(futures_util::stream::try_unfold(
        reply,
        |mut reply| async move {
            reply
                .chunk()
                .await
                .map(|chunk| chunk.map(|data| (data, reply)))
                .map_err(|_| trogonai_harness_host::http::HttpError::Transport {
                    message: "managed relay stream interrupted".into(),
                    possibly_delivered: true,
                })
        },
    )))
}

pub(super) fn native_stream(
    body: super::ResponseBody,
    deadline: tokio::time::Instant,
    expires: std::time::SystemTime,
) -> super::ResponseBody {
    let limit = trogon_connector_relay::TransportLimits::platform().max_response_content;
    Box::pin(stream::try_unfold(
        (body, limit),
        move |(mut body, remaining)| async move {
            let next = tokio::time::timeout_at(deadline, body.next())
                .await
                .map_err(|_| HttpError::Timeout)?;
            if tokio::time::Instant::now() >= deadline || std::time::SystemTime::now() >= expires {
                return Err(HttpError::Timeout);
            }
            let Some(bytes) = next.transpose()? else {
                return Ok(None);
            };
            let remaining = remaining.checked_sub(bytes.len()).ok_or_else(|| HttpError::Transport {
                message: "managed relay stream exceeds the response limit".into(),
                possibly_delivered: true,
            })?;
            Ok(Some((bytes, (body, remaining))))
        },
    ))
}

pub(super) fn until_expiry(
    events: super::EventStream,
    deadline: tokio::time::Instant,
    expires: std::time::SystemTime,
) -> super::EventStream {
    Box::pin(stream::unfold(Some(events), move |events| async move {
        let mut events = events?;
        let next = tokio::time::timeout_at(deadline, events.next()).await;
        match next {
            Ok(next) if tokio::time::Instant::now() < deadline && std::time::SystemTime::now() < expires => {
                next.map(|event| (event, Some(events)))
            }
            _ => Some((
                Err(ProviderError::OutcomeUnknown("managed stream expired".into())),
                None,
            )),
        }
    }))
}

#[cfg(test)]
mod tests;
