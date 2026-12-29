//! The pinned model route: the host adds the address and the credential.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::sync::oneshot;
use tokio::time::Instant;
use trogonai_harness_config::{Auth, Definition};
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport, ResponseBody};
use trogonai_harness_types::Credential;
use wasmtime::StoreContextMut;
use wasmtime::component::{
    Accessor, Destination, FutureReader, HasSelf, StreamProducer, StreamReader, StreamResult, VecBuffer,
};

use super::HostedState;
use super::bindings::trogonstack::trogonai::hosted_model::{
    ExchangeError, Host, HostWithStore, Response, TransportFailure,
};
use super::bindings::trogonstack::trogonai::types::Field;
use super::constants::{MAX_REQUEST_BYTES, REQUEST_HEADERS};

/// A provider that takes no credential has no place in a hosted launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the hosted provider names no credential")]
pub struct UnusableCredentialError;

/// The route, its credential and the transport that reaches it.
pub struct HostedModel {
    url: String,
    credential: (&'static str, String),
    session_header: Option<String>,
    transport: Arc<dyn HttpTransport>,
}

impl HostedModel {
    /// Pins `definition`'s model route and holds `credential` for it.
    ///
    /// # Errors
    /// Refuses a definition that names no credential.
    pub fn new(
        definition: &Definition,
        credential: &Credential,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self, UnusableCredentialError> {
        Ok(Self {
            url: definition.request_url(),
            credential: match definition.auth {
                Auth::Bearer(_) => ("authorization", format!("Bearer {}", credential.expose())),
                Auth::ApiKeyHeader(_) => ("x-api-key", credential.expose().to_owned()),
                Auth::None => return Err(UnusableCredentialError),
            },
            session_header: definition.session_header.as_ref().map(|name| name.as_str().to_owned()),
            transport,
        })
    }

    fn request(&self, headers: Vec<Field>, body: Vec<u8>) -> Result<HttpRequest, HttpError> {
        if body.len() > MAX_REQUEST_BYTES {
            return Err(HttpError::InvalidRequest("hosted request is too large".to_owned()));
        }
        let mut request = HttpRequest::post_json(&self.url, body).unredirected();
        for Field { name, value } in headers {
            if !REQUEST_HEADERS.contains(&name.as_str()) && self.session_header.as_ref() != Some(&name) {
                return Err(HttpError::InvalidRequest("unadmitted hosted request header".to_owned()));
            }
            request = request.header(name, value);
        }
        let (name, value) = &self.credential;
        Ok(request.header(*name, value))
    }

    async fn post(&self, headers: Vec<Field>, body: Vec<u8>, deadline: Instant) -> Result<HttpResponse, HttpError> {
        let request = self.request(headers, body)?;
        // An already-polled guest can reach this import before the timer polls again.
        if Instant::now() >= deadline {
            return Err(HttpError::Timeout);
        }
        self.transport.send(request).await
    }
}

fn exchange_error(error: HttpError) -> ExchangeError {
    match error {
        HttpError::Transport {
            message,
            possibly_delivered,
        } => ExchangeError::Transport(TransportFailure {
            message,
            possibly_delivered,
        }),
        HttpError::Timeout => ExchangeError::Timeout,
        HttpError::StreamStalled => ExchangeError::StreamStalled,
        HttpError::Cancelled => ExchangeError::Cancelled,
        HttpError::InvalidRequest(reason) => ExchangeError::Refused(reason),
    }
}

impl Host for HostedState {}

impl HostWithStore<HostedState> for HasSelf<HostedState> {
    fn post(
        accessor: &Accessor<HostedState, Self>,
        headers: Vec<Field>,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<Response, ExchangeError>> + Send {
        let admitted = accessor.with(|mut access| {
            let state = access.get();
            state
                .admission
                .spend()
                .then(|| (Arc::clone(&state.model), state.deadline))
        });
        async move {
            let (model, deadline) = admitted
                .ok_or_else(|| ExchangeError::Refused("model call was not approved by the client".to_owned()))?;
            let response = model.post(headers, body, deadline).await.map_err(exchange_error)?;
            let (verdict, completed) = oneshot::channel();
            accessor
                .with(|mut access| {
                    Ok(Response {
                        status: response.status,
                        headers: response
                            .headers
                            .into_iter()
                            .map(|(name, value)| Field { name, value })
                            .collect(),
                        body: StreamReader::new(
                            &mut access,
                            BodyProducer {
                                body: response.body,
                                verdict: Some(verdict),
                            },
                        )?,
                        completed: FutureReader::new(&mut access, async move {
                            wasmtime::error::Ok(completed.await.unwrap_or(Err(ExchangeError::Cancelled)))
                        })?,
                    })
                })
                .map_err(|error: wasmtime::Error| {
                    ExchangeError::Transport(TransportFailure {
                        message: error.to_string(),
                        possibly_delivered: true,
                    })
                })
        }
    }
}

/// Dropping this drops the native body, which aborts the request.
struct BodyProducer {
    body: ResponseBody,
    verdict: Option<oneshot::Sender<Result<(), ExchangeError>>>,
}

impl BodyProducer {
    fn end(&mut self, verdict: Result<(), ExchangeError>) -> StreamResult {
        if let Some(sender) = self.verdict.take() {
            let _ = sender.send(verdict);
        }
        StreamResult::Dropped
    }
}

impl<D: 'static> StreamProducer<D> for BodyProducer {
    type Item = u8;
    type Buffer = VecBuffer<u8>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, Self::Item, Self::Buffer>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        if destination.remaining(&mut store)? == Some(0) {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        Poll::Ready(Ok(match self.body.as_mut().poll_next(cx) {
            Poll::Pending if finish => StreamResult::Cancelled,
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Some(Ok(chunk))) if chunk.is_empty() => {
                // An endless stream of empty chunks must still give the deadline a poll.
                if finish {
                    return Poll::Ready(Ok(StreamResult::Cancelled));
                }
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Poll::Ready(Some(Ok(chunk))) => {
                destination.set_buffer(chunk.to_vec().into());
                StreamResult::Completed
            }
            Poll::Ready(Some(Err(error))) => self.end(Err(exchange_error(error))),
            Poll::Ready(None) => self.end(Ok(())),
        }))
    }
}

#[cfg(test)]
mod tests;
