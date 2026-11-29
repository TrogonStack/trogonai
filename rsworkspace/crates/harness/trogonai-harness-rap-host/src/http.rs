//! Callback HTTP admission for an embedding-owned, single-request connection.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;

use ::http::header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE};
use ::http::{HeaderValue, Method as HttpMethod, Request, Response, StatusCode};
use bytes::Bytes;
use http_body::Body;
use http_body_util::Full;
use trogonai_harness_host::http::Method;
use trogonai_harness_types::SecretBytes;

use crate::{CallbackRequest, MAX_CALLBACK_BODY_BYTES, RapError, RapHost};

/// Stops connection reads before a rejected body can trigger protocol draining.
pub trait ReadFence: Send + Sync {
    /// Vetoes further wrapped transport reads; response writes remain available.
    fn close(&self);
}

/// Sanitized failure of the callback HTTP adapter itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CallbackHttpError {
    /// Callback HTTP support is unavailable.
    #[error("callback HTTP adapter not implemented")]
    NotImplemented,
}

/// A route already bound to one host-owned producer, operation and journal.
pub struct CallbackHttp {
    host: Arc<RapHost>,
}

impl CallbackHttp {
    /// Composes authority without binding a listener or reading a request.
    #[must_use]
    pub fn new(host: Arc<RapHost>) -> Self {
        Self { host }
    }

    /// Authenticates synchronously before the returned future may poll the body.
    ///
    /// The caller supplies a single-request connection and closes it after the
    /// response. The encoded callback cap remains MAX_CALLBACK_BODY_BYTES.
    pub fn handle<B>(
        &self,
        request: Request<B>,
        reads: Arc<dyn ReadFence>,
    ) -> impl Future<Output = Result<Response<Full<Bytes>>, CallbackHttpError>> + Send + 'static + use<B>
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: Send + 'static,
    {
        let (parts, body) = request.into_parts();
        let mut body = FencedBody {
            inner: Box::pin(body),
            reads,
        };
        let mut headers = parts.headers.get_all(AUTHORIZATION).iter();
        let first = headers.next();
        let duplicate_authorization = headers.next().is_some();
        let authorization = if duplicate_authorization {
            None
        } else {
            first.map(|value| SecretBytes::new(value.as_bytes().to_vec()))
        };
        let verified = verify(&self.host, authorization.as_ref());
        let refused = duplicate_authorization || verified.is_err();
        if refused {
            body.reads.close();
        }
        let mut media = parts.headers.get_all(CONTENT_TYPE).iter();
        let first = media.next();
        let content_type = if media.next().is_some() {
            None
        } else {
            first.and_then(|value| value.to_str().ok()).map(str::to_owned)
        };
        let metadata_refusal = if parts.method != HttpMethod::POST {
            Some(StatusCode::METHOD_NOT_ALLOWED)
        } else if !content_type
            .as_deref()
            .is_some_and(|media| media.eq_ignore_ascii_case("application/json"))
        {
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE)
        } else {
            None
        };
        if metadata_refusal.is_some() {
            body.reads.close();
        }
        let host = Arc::clone(&self.host);
        async move {
            if refused {
                return Ok(response(StatusCode::UNAUTHORIZED));
            }
            if let Some(refusal) = metadata_refusal {
                return Ok(response(match verify(&host, authorization.as_ref()) {
                    Ok(()) => refusal,
                    Err(error) => status(error),
                }));
            }
            let mut bytes = Vec::with_capacity(MAX_CALLBACK_BODY_BYTES);
            while let Some(frame) = poll_fn(|context| body.inner.as_mut().poll_frame(context)).await {
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(_) => {
                        body.reads.close();
                        return Ok(response(StatusCode::BAD_REQUEST));
                    }
                };
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                if data.len() > MAX_CALLBACK_BODY_BYTES.saturating_sub(bytes.len()) {
                    body.reads.close();
                    return Ok(response(StatusCode::PAYLOAD_TOO_LARGE));
                }
                bytes.extend_from_slice(&data);
            }
            body.reads.close();
            let result = host
                .handle_request(CallbackRequest {
                    method: Method::Post,
                    content_type: content_type.as_deref(),
                    authorization: authorization.as_ref(),
                    body: &bytes,
                })
                .await;
            Ok(response(match result {
                Ok(_) => StatusCode::OK,
                Err(error) => status(error),
            }))
        }
    }
}

struct FencedBody<B> {
    inner: Pin<Box<B>>,
    reads: Arc<dyn ReadFence>,
}

impl<B> Drop for FencedBody<B> {
    fn drop(&mut self) {
        self.reads.close();
    }
}

fn verify(host: &RapHost, authorization: Option<&SecretBytes>) -> Result<(), RapError> {
    host.binding
        .verifier
        .verify(&host.binding.producer, authorization)
        .map_err(|_| RapError::Unauthorized)
}

fn status(error: RapError) -> StatusCode {
    match error {
        RapError::Unauthorized => StatusCode::UNAUTHORIZED,
        RapError::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
        RapError::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        RapError::InvalidPayload => StatusCode::BAD_REQUEST,
        RapError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        RapError::ScopeMismatch => StatusCode::FORBIDDEN,
        RapError::UnknownOperation => StatusCode::NOT_FOUND,
        RapError::Conflict => StatusCode::CONFLICT,
        RapError::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        RapError::PersistenceUnacknowledged => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn response(status: StatusCode) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}
