//! One bounded usage GET: where it goes, what it carries, and what its
//! answer means.

use futures_util::StreamExt;
use trogonai_harness_gateway::GatewayEndpoint;
use trogonai_harness_gateway::bounded::{BoundedFailure, cancellation, run_bounded};
use trogonai_harness_host::{CancelToken, HttpError, HttpRequest, HttpTransport, ResponseBody, Timer};
use trogonai_harness_types::gateway::Credential as Bearer;

use crate::report::{MAX_BODY_BYTES, RequestPath};

mod constants;
pub use constants::TIMEOUT;
use constants::{CHATGPT_ORIGIN, GROK_ORIGIN, USER_AGENT, VERCEL_API_ORIGIN};

/// Which service a request goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// AI Gateway, for `/v1/report`.
    Gateway,
    /// The Vercel API, for a member's budget.
    VercelApi,
    /// ChatGPT, for a Codex plan's limits and activity.
    Chatgpt,
    /// The Grok CLI proxy, for a Grok plan's billing.
    Grok,
}

/// Where each service is reached. Every one of them receives the bearer, so
/// only the production origins or a loopback origin a test stood up are
/// accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origins {
    gateway: GatewayEndpoint,
    vercel_api: String,
    chatgpt: String,
    grok: String,
}

impl Default for Origins {
    fn default() -> Self {
        Self::production()
    }
}

impl Origins {
    /// The hosted services.
    #[must_use]
    pub fn production() -> Self {
        Self {
            gateway: GatewayEndpoint::production(),
            vercel_api: VERCEL_API_ORIGIN.to_owned(),
            chatgpt: CHATGPT_ORIGIN.to_owned(),
            grok: GROK_ORIGIN.to_owned(),
        }
    }

    /// The hosted services, each moved to its loopback override when one is
    /// given. An override that is not a loopback HTTP origin is ignored.
    #[must_use]
    pub fn resolve(
        gateway: GatewayEndpoint,
        vercel_api: Option<&str>,
        chatgpt: Option<&str>,
        grok: Option<&str>,
    ) -> Self {
        let loopback = |raw: Option<&str>, fallback: &str| {
            raw.and_then(GatewayEndpoint::from_override)
                .map_or_else(|| fallback.to_owned(), |e| e.origin().to_owned())
        };
        Self {
            gateway,
            vercel_api: loopback(vercel_api, VERCEL_API_ORIGIN),
            chatgpt: loopback(chatgpt, CHATGPT_ORIGIN),
            grok: loopback(grok, GROK_ORIGIN),
        }
    }

    /// The origin of `service`.
    #[must_use]
    pub fn of(&self, service: Service) -> &str {
        match service {
            Service::Gateway => self.gateway.origin(),
            Service::VercelApi => &self.vercel_api,
            Service::Chatgpt => &self.chatgpt,
            Service::Grok => &self.grok,
        }
    }
}

/// One usage GET.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// Where it goes.
    pub service: Service,
    /// The path and query under the service's origin.
    pub path: &'a RequestPath,
    /// The sign-in's token.
    pub bearer: &'a Bearer,
    /// Sent as `x-vercel-ai-gateway-team` when set.
    pub team: Option<&'a str>,
    /// The provider account: `chatgpt-account-id` for ChatGPT, `x-userid` for
    /// Grok.
    pub account_id: Option<&'a str>,
}

impl Request<'_> {
    /// The HTTP request, which never follows a redirect so the bearer stays
    /// with the origin it was meant for.
    #[must_use]
    pub fn http(&self, origins: &Origins) -> HttpRequest {
        let url = format!("{}{}", origins.of(self.service), self.path);
        let mut request = HttpRequest::get(url)
            .unredirected()
            .header("user-agent", USER_AGENT)
            .header("accept", "application/json")
            .header("accept-encoding", "identity")
            .header("authorization", format!("Bearer {}", self.bearer.expose()));
        if let Some(team) = self.team {
            request = request.header("x-vercel-ai-gateway-team", team);
        }
        match (self.service, self.account_id) {
            (Service::Chatgpt, Some(account)) => {
                request = request
                    .header("chatgpt-account-id", account)
                    .header("originator", "trogonai");
            }
            (Service::Grok, Some(account)) => {
                request = request
                    .header("X-XAI-Token-Auth", "xai-grok-cli")
                    .header("x-userid", account)
                    .header("x-grok-client-identifier", "trogonai");
            }
            _ => {}
        }
        request
    }
}

/// Why the last refresh failed. Cached numbers stay on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The service could not be reached in time.
    Network,
    /// 401 or 403: the service refused this sign-in.
    Refused,
    /// 402 or 404: this team or plan cannot read usage.
    NotAvailable,
    /// 429.
    RateLimited,
    /// A 5xx.
    Server,
    /// An answer that is not what the service documents.
    BadResponse,
    /// The cache could not take what was fetched.
    Cache,
    /// The runtime's local record of a provider without usage reports could not be read.
    Ledger,
}

impl Failure {
    /// The failure an HTTP status other than 200 maps to.
    #[must_use]
    pub const fn of_status(status: u16) -> Self {
        match status {
            401 | 403 => Self::Refused,
            402 | 404 => Self::NotAvailable,
            429 => Self::RateLimited,
            500.. => Self::Server,
            _ => Self::BadResponse,
        }
    }

    /// The name the JSON output uses.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Refused => "refused",
            Self::NotAvailable => "not_available",
            Self::RateLimited => "rate_limited",
            Self::Server => "server",
            Self::BadResponse => "bad_response",
            Self::Cache => "cache",
            Self::Ledger => "ledger",
        }
    }
}

/// Why a fetch stopped without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Somebody asked it to stop.
    Cancelled,
    /// It failed.
    Failed(Failure),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

/// What one fetch needs to reach the services.
#[derive(Clone, Copy)]
pub struct Reach<'a> {
    /// The HTTP client.
    pub transport: &'a dyn HttpTransport,
    /// What the timeout and the cancellation poll sleep on.
    pub timer: &'a dyn Timer,
    /// Stops the fetch.
    pub cancel: &'a CancelToken,
    /// Where the services are.
    pub origins: &'a Origins,
}

/// Sends `request` and returns the body of a 200, at most
/// [`MAX_BODY_BYTES`], within [`TIMEOUT`].
///
/// # Errors
///
/// [`Stop::Cancelled`] when cancelled, and otherwise the failure the
/// transport error or the status maps to.
pub async fn get(reach: Reach<'_>, request: Request<'_>) -> Result<Vec<u8>, Stop> {
    get_http(reach, request.http(reach.origins)).await
}

/// Reads a report through an explicitly authorized host, without a guest credential.
///
/// # Errors
///
/// Returns the same bounded failures as [`get`]. A host without usage authority denies it.
pub async fn get_host_authorized(reach: Reach<'_>, request: crate::host_authorized::Request) -> Result<Vec<u8>, Stop> {
    get_http(reach, request.http()).await
}

/// Reads a provider's plan limits from the URL its definition names.
///
/// # Errors
///
/// Returns the same bounded failures as [`get`].
pub async fn get_plan_usage(reach: Reach<'_>, plan: &crate::opencode::PlanUsage) -> Result<Vec<u8>, Stop> {
    get_http(reach, plan.http()).await
}

async fn get_http(reach: Reach<'_>, request: HttpRequest) -> Result<Vec<u8>, Stop> {
    let exchange = async {
        let response = reach.transport.send(request).await?;
        if response.status != 200 {
            return Ok(Err(Failure::of_status(response.status)));
        }
        read_capped(response.body).await
    };
    match run_bounded(
        reach.cancel,
        cancellation(reach.cancel, reach.timer),
        reach.timer.sleep(TIMEOUT),
        exchange,
    )
    .await
    {
        Err(BoundedFailure::Cancelled) | Ok(Err(HttpError::Cancelled)) => Err(Stop::Cancelled),
        Err(BoundedFailure::TimedOut) | Ok(Err(_)) => Err(Failure::Network.into()),
        Ok(Ok(Err(failure))) => Err(failure.into()),
        Ok(Ok(Ok(body))) => Ok(body),
    }
}

async fn read_capped(mut body: ResponseBody) -> Result<Result<Vec<u8>, Failure>, HttpError> {
    let mut collected = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if collected.len() + chunk.len() > MAX_BODY_BYTES {
            return Ok(Err(Failure::BadResponse));
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(Ok(collected))
}

#[cfg(test)]
mod tests;
