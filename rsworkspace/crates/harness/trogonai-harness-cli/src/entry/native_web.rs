//! Native web-search and web-fetch composition.
//!
//! The tools already exist in `trogonai_harness_tools`. This module is the production
//! registry wiring: a DNS resolver and HTTP GET connector for fetch, and a
//! Gateway search worker for search.

use std::io;
use std::net::{IpAddr, ToSocketAddrs};
use std::pin::pin;
use std::sync::{Arc, Mutex};

use crate::http_capture::ObservedHttpTransport as NativeHttpTransport;
use async_trait::async_trait;
use futures_channel::oneshot;
use futures_util::StreamExt;
use futures_util::future::{Either, pending, select};
use trogonai_harness_agent::search_worker::{
    WorkerAnswer, WorkerConfig, WorkerFailureError, WorkerStream, WorkerTurn, execute_search_worker,
};
use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_contracts::ProviderError;
use trogonai_harness_gateway::{ChatUrl, CredentialSeam, DEFAULT_MODEL, GatewayProvider};
use trogonai_harness_host::{Clock, HttpRequest, HttpTransport, Timer, Tracer};
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::web_search_backends::default_policy;
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy, WebSearchRuntime,
};
use trogonai_harness_tools::WebSearchTool;
use trogonai_harness_tools::http_fetch::{
    AddressResolver, ConnectorResponse, FetchOptions, PinnedConnector, PinnedTarget, TransportFailureError,
};
use trogonai_harness_tools::url_policy::is_public_address;
use trogonai_harness_tools::web_fetch::{FetchTransport, WebFetchTool};
use trogonai_harness_types::{Credential, HttpStatus, ModelId};

/// Registers production `web_search` and `web_fetch` tools on `registry`.
///
/// `clock` must be the one the tools' host reads, because a fetch's deadline
/// is a point on that clock's scale; `timer` is how a name lookup waits for it.
pub fn register_native_web_tools(
    registry: &mut Registry,
    search: Arc<dyn SearchProvider>,
    tracer: Arc<Tracer>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
) {
    register_native_web_tools_fetching(
        registry,
        search,
        tracer,
        FetchTransport::new(
            Arc::new(NativeDnsResolver::system(clock, timer)),
            Arc::new(NativePinnedHttpConnector {
                transport: NativeHttpTransport::new(),
            }),
        ),
    );
}

/// `pub(crate)` (rather than private) so `ask::run`'s tests can drive the
/// exact shipped registration this crate wires in production, swapping only
/// the search provider and fetch transport for fakes -- the same tool
/// construction, `WebSearchTool::new().searching_with(..)` and
/// `WebFetchTool::new().fetching_through(..)`, that a real run gets.
#[expect(
    clippy::expect_used,
    reason = "web_search and web_fetch have shipped names distinct from every other tool's"
)]
pub(crate) fn register_native_web_tools_fetching(
    registry: &mut Registry,
    search: Arc<dyn SearchProvider>,
    tracer: Arc<Tracer>,
    fetch: FetchTransport,
) {
    let runtime = Arc::new(WebSearchRuntime::new(search, tracer));
    registry
        .register(Arc::new(WebSearchTool::new().searching_with(runtime)))
        .expect("web_search has a distinct shipped name");
    registry
        .register(Arc::new(WebFetchTool::new().fetching_through(fetch)))
        .expect("web_fetch has a distinct shipped name");
}

/// A Gateway-backed search provider. Missing credentials are reported as
/// unconfigured rather than as a missing tool.
pub struct NativeGatewaySearchProvider {
    policy: WebSearchPolicy,
    transport: NativeHttpTransport,
    credentials: Arc<dyn CredentialSeam>,
    model: ModelId,
    chat_url: ChatUrl,
}

#[derive(Debug)]
struct FixedSearchCredential {
    credential: Option<Credential>,
    gateway_team: Option<String>,
}

impl CredentialSeam for FixedSearchCredential {
    fn credential(&self) -> Option<Credential> {
        self.credential.clone()
    }

    fn gateway_team(&self) -> Option<String> {
        self.gateway_team.clone()
    }
}

/// Reads the credential and gateway team live from the shared startup cell
/// `install_resolved_credential` writes to, rather than the one-time
/// snapshot [`FixedSearchCredential`] takes at registration -- so a
/// credential that resolves after the first frame is visible here for the
/// rest of the session instead of being missed for good.
#[derive(Debug)]
pub struct LiveStartupCredentialSeam {
    startup: Arc<Mutex<Option<Arc<StartupState>>>>,
}

impl LiveStartupCredentialSeam {
    /// Reads credentials from the shared startup cell.
    pub fn new(startup: Arc<Mutex<Option<Arc<StartupState>>>>) -> Self {
        Self { startup }
    }

    fn snapshot(&self) -> Option<Arc<StartupState>> {
        self.startup
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl CredentialSeam for LiveStartupCredentialSeam {
    fn credential(&self) -> Option<Credential> {
        self.snapshot()?
            .credential
            .as_ref()
            .map(|credential| credential.token.clone())
    }

    fn gateway_team(&self) -> Option<String> {
        self.snapshot()?
            .credential
            .as_ref()
            .and_then(|credential| credential.gateway_team().map(str::to_owned))
    }
}

impl NativeGatewaySearchProvider {
    /// Builds a provider that searches with a fixed credential and gateway team.
    pub fn new(api_key: Option<Credential>, gateway_team: Option<String>, transport: NativeHttpTransport) -> Self {
        Self::from_seam(
            Arc::new(FixedSearchCredential {
                credential: api_key,
                gateway_team,
            }),
            transport,
        )
    }

    /// Builds a provider that reads its credential and gateway team from `credentials` on each search.
    pub fn from_seam(credentials: Arc<dyn CredentialSeam>, transport: NativeHttpTransport) -> Self {
        Self {
            policy: default_policy(),
            transport,
            credentials,
            model: const { ModelId::from_static(DEFAULT_MODEL) },
            chat_url: ChatUrl::default(),
        }
    }
}

#[async_trait]
impl SearchProvider for NativeGatewaySearchProvider {
    fn policy(&self) -> &WebSearchPolicy {
        &self.policy
    }

    fn worker_model(&self) -> &str {
        self.model.as_str()
    }

    async fn execute(
        &self,
        request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        let Some(api_key) = self.credentials.credential() else {
            return Err(SearchProviderError::Unconfigured);
        };
        let worker = SearchWorker {
            transport: self.transport.clone(),
            gateway_team: self.credentials.gateway_team(),
        };
        let config = WorkerConfig::new(api_key, self.model.clone(), self.chat_url.clone(), 1);
        execute_search_worker(&worker, &config, &request, &request.cancel)
            .await
            .map_err(map_worker_failure)
    }
}

struct SearchWorker<T> {
    transport: T,
    /// The team the search turn bills to, which an `trogonai-agent login` credential has
    /// to name or the gateway refuses the turn with HTTP 401.
    gateway_team: Option<String>,
}

#[async_trait]
impl<T: HttpTransport + Clone + std::fmt::Debug + Send + Sync + 'static> WorkerStream for SearchWorker<T> {
    async fn stream(&self, turn: WorkerTurn<'_>) -> Result<WorkerAnswer, ProviderError> {
        let mut provider = GatewayProvider::new(self.transport.clone(), turn.config.api_key.clone());
        if let Some(team) = &self.gateway_team {
            provider = provider.billed_to(team.clone());
        }
        let prepared = provider
            .send_prepared(turn.config.chat_url.as_str(), &turn.config.model, turn.payload)
            .await?;
        Ok(WorkerAnswer {
            status: prepared.status,
            completion: prepared.completion,
        })
    }
}

fn map_worker_failure(failure: WorkerFailureError) -> SearchProviderError {
    match failure {
        WorkerFailureError::Cancelled => SearchProviderError::Cancelled,
        WorkerFailureError::Undescribable(_) | WorkerFailureError::Malformed(_) => {
            SearchProviderError::Backend(failure.to_string())
        }
        WorkerFailureError::Stream(error) => SearchProviderError::Backend(error.to_string()),
        WorkerFailureError::Refused(_) => SearchProviderError::Backend(failure.to_string()),
        WorkerFailureError::Unreadable(_) => SearchProviderError::Backend(failure.to_string()),
    }
}

/// A blocking name lookup: every address the system resolver answers for a
/// `host:port` target.
type HostLookup = Arc<dyn Fn(&str) -> io::Result<Vec<IpAddr>> + Send + Sync>;

struct NativeDnsResolver {
    lookup: HostLookup,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
}

impl NativeDnsResolver {
    /// A resolver that asks the operating system.
    fn system(clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self {
            lookup: Arc::new(system_lookup),
            clock,
            timer,
        }
    }
}

fn system_lookup(target: &str) -> io::Result<Vec<IpAddr>> {
    Ok(target.to_socket_addrs()?.map(|addr| addr.ip()).collect())
}

#[async_trait]
impl AddressResolver for NativeDnsResolver {
    async fn resolve(
        &self,
        host: &str,
        port: u16,
        options: &FetchOptions,
    ) -> Result<Vec<IpAddr>, TransportFailureError> {
        options.check_control(self.clock.as_ref())?;
        let lookup = Arc::clone(&self.lookup);
        let target = format!("{host}:{port}");
        let (answer, answered) = oneshot::channel();
        // A system lookup cannot be interrupted, so it runs on a thread of its
        // own: the caller's executor keeps going, and a cancelled or expired
        // fetch walks away from the thread instead of joining it.
        std::thread::Builder::new()
            .name("trogonai-dns".to_owned())
            .spawn(move || {
                let _ = answer.send(lookup(&target));
            })
            .map_err(|error| TransportFailureError::Network(error.to_string()))?;
        let found = match select(answered, pin!(self.stopped(options))).await {
            Either::Left((Ok(found), _)) => found,
            Either::Left((Err(oneshot::Canceled), _)) => {
                return Err(TransportFailureError::Network(
                    "the name lookup ended without an answer".to_owned(),
                ));
            }
            Either::Right((stopped, _)) => return Err(stopped),
        };
        let addresses: Vec<IpAddr> = found
            .map_err(|error| TransportFailureError::Network(error.to_string()))?
            .into_iter()
            .filter(|addr| is_public_address(*addr))
            .collect();
        if addresses.is_empty() {
            return Err(TransportFailureError::Network(
                "the name did not resolve to a public address".to_owned(),
            ));
        }
        Ok(addresses)
    }
}

impl NativeDnsResolver {
    /// Settles once `options` tells the fetch to stop, with the reason.
    async fn stopped(&self, options: &FetchOptions) -> TransportFailureError {
        let cancelled = async {
            match &options.cancel {
                Some(cancel) => cancel.cancelled().await,
                None => pending().await,
            }
        };
        let expired = async {
            let Some(deadline) = options.deadline else {
                return pending().await;
            };
            loop {
                let remaining = deadline.at.saturating_sub(self.clock.elapsed());
                if remaining.is_zero() {
                    return;
                }
                self.timer.sleep(remaining).await;
            }
        };
        match select(pin!(cancelled), pin!(expired)).await {
            Either::Left(_) => TransportFailureError::Cancelled,
            Either::Right(_) => TransportFailureError::Timeout,
        }
    }
}

struct NativePinnedHttpConnector {
    transport: NativeHttpTransport,
}

#[async_trait]
impl PinnedConnector for NativePinnedHttpConnector {
    async fn get(
        &self,
        target: &PinnedTarget<'_>,
        _options: &FetchOptions,
    ) -> Result<ConnectorResponse, TransportFailureError> {
        let request = HttpRequest::get(target.url.retrieval_url())
            .header("Host", target.host_header)
            .unredirected();
        let mut response = self
            .transport
            .send(request)
            .await
            .map_err(|error| TransportFailureError::Network(error.to_string()))?;
        let mut body = Vec::new();
        while let Some(chunk) = response.body.next().await {
            let chunk = chunk.map_err(|error| TransportFailureError::Network(error.to_string()))?;
            body.extend_from_slice(&chunk);
        }
        let header = |name: &str| response.headers.get(name).map(|value| value.as_bytes().to_vec());
        Ok(ConnectorResponse {
            status: HttpStatus::new(response.status),
            body,
            location: header("location"),
            content_encoding: header("content-encoding"),
            content_encoding_count: if response.headers.contains_key("content-encoding") {
                1
            } else {
                0
            },
            content_type: header("content-type"),
        })
    }
}

#[cfg(test)]
mod tests;
