use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method, ResponseBody};
use wit_bindgen::rt::async_support::{FutureReader, StreamReader, StreamResult};

use crate::bindings::trogonstack::trogonai::hosted_model::{self, ExchangeError};
use crate::bindings::trogonstack::trogonai::types::Field;

const CHUNK_BYTES: usize = 16 * 1024;

/// The host's model route. `url` only recognizes requests meant for it; the
/// host never learns a destination from the guest.
#[derive(Clone)]
pub(super) struct PinnedModel {
    url: Arc<str>,
}

impl PinnedModel {
    pub(super) fn new(url: String) -> Self {
        Self { url: url.into() }
    }
}

#[async_trait]
impl HttpTransport for PinnedModel {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        if *request.url != *self.url || request.method != Method::Post {
            return Err(HttpError::InvalidRequest("unadmitted hosted request".to_owned()));
        }
        let headers = request
            .headers
            .into_iter()
            .filter(|(name, _)| !matches!(name.as_str(), "authorization" | "x-api-key"))
            .map(|(name, value)| Field { name, value })
            .collect();
        let body = request.body.map(|body| body.to_vec()).unwrap_or_default();
        let response = hosted_model::post(headers, body).await.map_err(http_error)?;
        Ok(HttpResponse {
            status: response.status,
            headers: response
                .headers
                .into_iter()
                .map(|field| (field.name, field.value))
                .collect(),
            body: response_body(response.body, response.completed),
        })
    }
}

fn http_error(error: ExchangeError) -> HttpError {
    match error {
        ExchangeError::Refused(reason) => HttpError::InvalidRequest(reason),
        ExchangeError::Transport(failure) => HttpError::Transport {
            message: failure.message,
            possibly_delivered: failure.possibly_delivered,
        },
        ExchangeError::Timeout => HttpError::Timeout,
        ExchangeError::StreamStalled => HttpError::StreamStalled,
        ExchangeError::Cancelled => HttpError::Cancelled,
    }
}

/// Ends with the host's verdict, so a cut reply is not mistaken for a whole one.
fn response_body(body: StreamReader<u8>, completed: FutureReader<Result<(), ExchangeError>>) -> ResponseBody {
    Box::pin(futures_util::stream::unfold(
        Some((body, completed)),
        |state| async move {
            let (mut body, completed) = state?;
            loop {
                let (status, bytes) = body.read(Vec::with_capacity(CHUNK_BYTES)).await;
                if !bytes.is_empty() {
                    return Some((Ok(Bytes::from(bytes)), Some((body, completed))));
                }
                if !matches!(status, StreamResult::Complete(_)) {
                    break;
                }
            }
            completed.await.err().map(|error| (Err(http_error(error)), None))
        },
    ))
}
