//! Explicit provider authority for bounded terminal usage reports over standard WASI HTTP.

use std::future::Future;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use http::uri::Scheme;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use serde_json::Value;
use trogonai_harness_auth::SelectedCredential;
use trogonai_harness_host::{CancelToken, HttpError as TransportError, HttpTransport, Timer};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_usage::cache::Identity;
use trogonai_harness_usage::credential::Credential;
use trogonai_harness_usage::fetch::{self, Failure, Origins, Reach, Service, Stop};
use trogonai_harness_usage::host_authorized::Request;
use trogonai_harness_usage::report::{ModelRow, Scope, parse_model_rows, report_path};
use wasmtime_wasi_http::{Error, RequestOptions, WasiHttpHooks};

use crate::json_object::object;

type Body = UnsyncBoxBody<Bytes, Error>;
type Io = Box<dyn Future<Output = Result<(), Error>> + Send>;
type Outcome = Result<(http::Response<Body>, Io), Error>;

/// Host-only credential resolution for an explicitly granted usage surface.
#[async_trait]
pub trait UsageAuthority: Send + Sync {
    /// Resolves live authority without returning it to a component.
    async fn resolve(&self, cancel: &CancelToken) -> Result<SelectedCredential, TransportError>;
}

struct BoundAuthority {
    identity: Identity,
    leased: Vec<trogonai_harness_types::Credential>,
}

/// An explicit opt-in to host-authorized AI Gateway report GETs.
/// Generic network grants never create this authority.
pub struct UsageHttpGrant {
    authority: Arc<dyn UsageAuthority>,
    transport: Arc<dyn HttpTransport>,
    timer: Arc<dyn Timer>,
    identity: Arc<Mutex<Option<BoundAuthority>>>,
    fallback: Option<crate::NetworkGrant>,
    cancellation: CancelToken,
}

impl UsageHttpGrant {
    /// Grants only canonical AI Gateway report reads for the resolved host sign-in.
    #[must_use]
    pub fn new(authority: Arc<dyn UsageAuthority>, transport: Arc<dyn HttpTransport>, timer: Arc<dyn Timer>) -> Self {
        Self {
            authority,
            transport,
            timer,
            identity: Arc::new(Mutex::new(None)),
            fallback: None,
            cancellation: CancelToken::new(),
        }
    }

    /// Preserves a separately selected ordinary network grant without lending it credentials.
    #[must_use]
    pub fn with_network(mut self, network: crate::NetworkGrant) -> Self {
        self.fallback = Some(network);
        self
    }

    /// Cancels provider resolution and outstanding reads when the host closes the capability.
    #[must_use]
    pub fn with_cancellation(mut self, cancellation: CancelToken) -> Self {
        self.cancellation = cancellation;
        self
    }
}

impl WasiHttpHooks for UsageHttpGrant {
    fn is_supported_scheme(&mut self, scheme: &Scheme) -> bool {
        *scheme == Scheme::HTTPS
    }

    fn default_scheme(&mut self) -> Option<Scheme> {
        None
    }

    #[expect(
        clippy::expect_used,
        reason = "the authority was bound just above in the same critical section"
    )]
    fn send_request(
        &mut self,
        request: http::Request<Body>,
        options: Option<RequestOptions>,
        response_io: Io,
    ) -> Box<dyn Future<Output = Outcome> + Send> {
        let url = request.uri().to_string();
        let target = Request::from_url(&url);
        let is_report = request.uri().host() == Some("ai-gateway.vercel.sh") && request.uri().path() == "/v1/report";
        let Some(target) = target else {
            if !is_report && let Some(network) = &mut self.fallback {
                return network.send_request(request, options, response_io);
            }
            return Box::new(async { Err(Error::HttpRequestDenied) });
        };
        if request.method() != http::Method::GET
            || request.headers().contains_key("authorization")
            || request.headers().contains_key("x-vercel-ai-gateway-team")
            || request.headers().contains_key("chatgpt-account-id")
        {
            return Box::new(async { Err(Error::HttpRequestDenied) });
        }
        let authority = Arc::clone(&self.authority);
        let transport = Arc::clone(&self.transport);
        let timer = Arc::clone(&self.timer);
        let identity = Arc::clone(&self.identity);
        let cancel = self.cancellation.clone();
        let timeout = options.map_or(fetch::TIMEOUT, |options| {
            [
                options.connect_timeout,
                options.first_byte_timeout,
                options.between_bytes_timeout,
            ]
            .into_iter()
            .flatten()
            .fold(fetch::TIMEOUT, std::cmp::min)
        });
        Box::new(async move {
            let exchange = async {
                let selected = authority.resolve(&cancel).await.map_err(|_| Error::HttpRequestDenied)?;
                let credential = Credential::from_selected(&selected)
                    .filter(|credential| {
                        credential.scope.reads_reports()
                            && (credential.scope != Scope::Member || credential.team.is_some())
                    })
                    .ok_or(Error::HttpRequestDenied)?;
                let next = Identity::of(
                    credential.scope,
                    &credential.subject,
                    credential.team.as_deref().unwrap_or_default(),
                );
                let leased = {
                    let mut current = identity.lock().map_err(|_| Error::HttpRequestDenied)?;
                    match current.as_mut() {
                        Some(previous) if previous.identity != next => {
                            return Err(Error::HttpRequestDenied);
                        }
                        Some(previous) => {
                            if !previous
                                .leased
                                .iter()
                                .any(|secret| secret.expose() == credential.bearer.expose())
                            {
                                previous.leased.push(credential.bearer.clone());
                            }
                        }
                        None => {
                            *current = Some(BoundAuthority {
                                identity: next,
                                leased: vec![credential.bearer.clone()],
                            })
                        }
                    }
                    current.as_ref().expect("authority was just bound").leased.clone()
                };
                let range = target.range();
                let path = report_path(credential.scope, range.first, range.last).ok_or(Error::HttpRequestDenied)?;
                let origins = Origins::production();
                let body = fetch::get(
                    Reach {
                        transport: transport.as_ref(),
                        timer: timer.as_ref(),
                        cancel: &cancel,
                        origins: &origins,
                    },
                    fetch::Request {
                        service: Service::Gateway,
                        path: &path,
                        bearer: &credential.bearer,
                        team: credential.team.as_deref(),
                        account_id: None,
                    },
                )
                .await;
                let body = match body {
                    Ok(body) => body,
                    Err(Stop::Cancelled) => return Err(Error::HttpRequestDenied),
                    Err(Stop::Failed(failure)) => {
                        return response(failure_status(failure), Vec::new());
                    }
                };
                let mut rows = match parse_model_rows(&body) {
                    Ok(rows) => rows,
                    Err(_) => return response(502, Vec::new()),
                };
                for row in &mut rows {
                    let mut scrubbed = row.model.clone();
                    for secret in &leased {
                        scrubbed = scrubbed.replace(secret.expose(), "[redacted]");
                    }
                    row.model = TerminalSafe::encode(scrubbed.as_bytes(), 256).into_string();
                }
                let results = rows.into_iter().map(result_json).collect::<Vec<_>>();
                let body = serde_json::to_vec(&object([("results", Value::Array(results))]))
                    .map_err(|_| Error::HttpRequestDenied)?;
                response(200, body)
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(Error::HttpRequestDenied),
                result = tokio::time::timeout(timeout, exchange) =>
                    result.unwrap_or(Err(Error::HttpResponseTimeout)),
            }
        })
    }
}

/// One model's usage as the guest reads it.
fn result_json(row: ModelRow) -> Value {
    let totals = row.totals;
    object([
        ("model", Value::from(row.model)),
        ("request_count", Value::from(totals.request_count)),
        ("input_tokens", Value::from(totals.input_tokens)),
        ("output_tokens", Value::from(totals.output_tokens)),
        ("cached_input_tokens", Value::from(totals.cache_read_tokens)),
        ("cache_creation_input_tokens", Value::from(totals.cache_write_tokens)),
        ("reasoning_tokens", Value::from(totals.reasoning_tokens)),
        ("total_cost", Value::from(totals.total_cost)),
        ("cache_hit_pct", Value::from(totals.cache_hit_pct())),
        ("http_failure_pct", Value::from(totals.error_pct())),
        ("p90_ttft_ms", Value::from(totals.p90_ttft_ms())),
        ("p90_tps", Value::from(totals.p90_tps())),
    ])
}

fn response(status: u16, bytes: Vec<u8>) -> Outcome {
    let body = Full::new(Bytes::from(bytes))
        .map_err(|never| match never {})
        .boxed_unsync();
    let response = http::Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(body)
        .map_err(|_| Error::HttpRequestDenied)?;
    Ok((response, Box::new(async { Ok(()) })))
}

fn failure_status(failure: Failure) -> u16 {
    match failure {
        Failure::Refused => 403,
        Failure::NotAvailable => 404,
        Failure::RateLimited => 429,
        Failure::Network => 504,
        Failure::Server | Failure::BadResponse | Failure::Cache | Failure::Ledger => 502,
    }
}

#[cfg(test)]
mod tests;
