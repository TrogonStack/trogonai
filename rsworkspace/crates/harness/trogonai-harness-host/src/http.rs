//! Network transport.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;

/// HTTP verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// `GET`
    Get,
    /// `POST`
    Post,
    /// `PUT`
    Put,
    /// `DELETE`
    Delete,
}

impl Method {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

/// A failed request.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    /// The connection could not be established or was lost.
    ///
    /// Carries whether the request may already have reached the provider, which decides whether
    /// a retry is safe.
    #[error("transport failure: {message}")]
    Transport {
        /// Host-supplied detail.
        message: String,
        /// Whether the request may already have been delivered.
        possibly_delivered: bool,
    },
    /// The request exceeded its deadline.
    #[error("request timed out")]
    Timeout,
    /// The response head arrived, then the stream went silent past the stall
    /// threshold.
    #[error("stream stalled")]
    StreamStalled,
    /// The caller cancelled the request.
    #[error("request cancelled")]
    Cancelled,
    /// The host rejected the request before sending it.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

impl HttpError {
    /// Whether resending the request risks duplicating a side effect.
    #[must_use]
    pub fn is_retry_safe(&self) -> bool {
        match self {
            Self::Transport { possibly_delivered, .. } => !possibly_delivered,
            Self::Timeout | Self::StreamStalled => false,
            Self::Cancelled | Self::InvalidRequest(_) => false,
        }
    }
}

/// What a transport does with a response that names somewhere else to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Redirects {
    /// Ask again at the new location, and answer with what was found there.
    #[default]
    Followed,
    /// Answer with the redirect itself, leaving its `location` to the caller.
    ///
    /// An OAuth authorization endpoint answers a granted request with a
    /// redirect back to the client, and that `location` carries the
    /// authorization code. Following it would send the code onward to a
    /// callback the caller is holding open itself, and hand back whatever the
    /// callback said instead of the code.
    Returned,
}

/// An outgoing request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// Verb.
    pub method: Method,
    /// Absolute URL.
    pub url: String,
    /// Headers, ordered so signing and tests are reproducible.
    pub headers: BTreeMap<String, String>,
    /// Request body.
    pub body: Option<Bytes>,
    /// What to do with a redirect.
    pub redirects: Redirects,
}

impl HttpRequest {
    /// A `GET` with no headers.
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            redirects: Redirects::Followed,
        }
    }

    /// A `POST` carrying a JSON body, with `content-type` set.
    #[must_use]
    pub fn post_json(url: impl Into<String>, body: impl Into<Bytes>) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".into(), "application/json".into());
        Self {
            method: Method::Post,
            url: url.into(),
            headers,
            body: Some(body.into()),
            redirects: Redirects::Followed,
        }
    }

    /// Adds a header.
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Asks for the redirect itself rather than what it points at.
    #[must_use]
    pub fn unredirected(mut self) -> Self {
        self.redirects = Redirects::Returned;
        self
    }
}

/// An incrementally delivered response body.
pub type ResponseBody = Pin<Box<dyn Stream<Item = Result<Bytes, HttpError>> + Send>>;

/// A response, with its body not yet consumed.
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers, lowercased by the host.
    pub headers: BTreeMap<String, String>,
    /// The body stream.
    pub body: ResponseBody,
}

impl HttpResponse {
    /// Whether the status is 2xx.
    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

impl std::fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

/// Semantic completion reported by the consumer of one HTTP response.
///
/// Dropping a stream alone never grants permission to preserve its unread tail.
#[derive(Clone, Debug, Default)]
pub struct ResponseCompletion(Arc<AtomicBool>);

impl ResponseCompletion {
    /// Grants bounded cleanup after a successful protocol completion.
    pub fn succeed(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Whether the consumer reported successful protocol completion.
    #[must_use]
    pub fn is_successful(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Something that can perform HTTP requests.
#[async_trait]
pub trait HttpTransport: Send + Sync {
    /// Sends a request and resolves once headers arrive, leaving the body to be
    /// streamed. Returning before the body completes is what lets the agent
    /// render tokens as they arrive.
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError>;

    /// Sends a response whose consumer explicitly reports semantic success.
    async fn send_with_completion(
        &self,
        request: HttpRequest,
        _completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        self.send(request).await
    }
}

/// Forwards to the transport underneath, so a caller generic over `T:
/// HttpTransport` can be handed a shared, dynamically dispatched one
/// (`Arc<dyn HttpTransport>`) without a wrapper type of its own.
#[async_trait]
impl<T: HttpTransport + ?Sized> HttpTransport for Arc<T> {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        (**self).send(request).await
    }

    async fn send_with_completion(
        &self,
        request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        (**self).send_with_completion(request, completion).await
    }
}
