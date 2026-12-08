//! Asking a hosted sandbox to run a command.
//!
//! A missing or unreadable reply cannot prove that the command did not run.
//! It reports unknown delivery so an embedding cannot safely retry locally.

use std::future::pending;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use serde::{Deserialize, Serialize};
use trogonai_harness_gateway::bounded::{BoundedFailure, cancellation, run_bounded};
use trogonai_harness_host::http::{HttpRequest, HttpTransport, ResponseBody as BodyStream};
use trogonai_harness_host::{CancelToken, Clock, Timer};

use crate::devbox::{DevboxCommandResult, DevboxControl, DevboxError, DevboxOutcome, DevboxProvider};

mod constants;
pub use constants::{ENDPOINT, HTTP_TIMEOUT, REPLY_LIMIT};

/// The credential a request is signed with.
///
/// Two environment variables can supply one. The workload identity token wins,
/// because a machine that has been issued one is running inside the account it
/// belongs to, while a personal token is whoever last exported it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VercelToken(String);

impl VercelToken {
    /// The credential to use, given what the environment offered.
    ///
    /// Reading them is the composition root's job; deciding between them is this.
    #[must_use]
    pub fn preferred(oidc_token: Option<&str>, token: Option<&str>) -> Option<Self> {
        oidc_token.or(token).map(|chosen| Self(chosen.to_owned()))
    }

    /// The credential itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The header value that carries it.
    #[must_use]
    pub fn authorization(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

#[derive(Serialize)]
struct RequestBody<'text> {
    command: &'static str,
    args: [&'text str; 2],
    cwd: &'text str,
    wait: bool,
}

/// One command, addressed and signed, ready for whoever can send it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VercelRequest {
    authorization: String,
    body: String,
}

impl VercelRequest {
    /// The request that asks the sandbox to run `command` in `cwd`.
    ///
    /// The command goes across as a shell line rather than a program and its
    /// arguments, because that is what the caller was handed and splitting it
    /// here would mean guessing at quoting somebody else already did.
    #[must_use]
    pub fn new(token: &VercelToken, command: &str, cwd: &str) -> Self {
        Self {
            authorization: token.authorization(),
            body: request_body(command, cwd),
        }
    }

    /// Where it goes.
    #[must_use]
    pub const fn endpoint(&self) -> &'static str {
        ENDPOINT
    }

    /// The credential header it carries.
    #[must_use]
    pub fn authorization(&self) -> &str {
        &self.authorization
    }

    /// The document it carries.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }
}

/// The document that asks the sandbox to run `command` in `cwd`.
#[expect(clippy::expect_used, reason = "a request of borrowed strings serializes")]
fn request_body(command: &str, cwd: &str) -> String {
    let body = RequestBody {
        command: "sh",
        args: ["-lc", command],
        cwd,
        wait: true,
    };
    serde_json::to_string(&body).expect("a request of borrowed strings serializes")
}

/// The reply did not say what a finished command says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the sandbox did not answer with a finished command")]
pub struct VercelParseError;

#[derive(Deserialize)]
struct ResponseBody {
    #[serde(rename = "exitCode")]
    exit_code: i64,
    stdout: String,
    stderr: String,
}

/// Reads what the sandbox said about a command it ran.
///
/// # Errors
///
/// Returns [`VercelParseError`] when the reply is not an object carrying an
/// exit status and both streams. All three are required: a reply missing one of
/// them is not a command that finished, whatever else it may be.
pub fn parse_response(body: &str, duration_ms: Option<u64>) -> Result<DevboxCommandResult, VercelParseError> {
    let parsed: ResponseBody = serde_json::from_str(body).map_err(|_| VercelParseError)?;
    Ok(DevboxCommandResult {
        exit_code: parsed.exit_code,
        stdout: parsed.stdout,
        stderr: parsed.stderr,
        duration_ms,
    })
}

/// How long a run took, in milliseconds.
///
/// A finish that reads as earlier than its start is nothing rather than a
/// negative duration: the clock moved, the command did not run backwards.
#[must_use]
pub fn elapsed_ms(started: Duration, finished: Duration) -> u64 {
    u64::try_from(finished.saturating_sub(started).as_millis()).unwrap_or(u64::MAX)
}

/// Whoever can actually put a request on the wire.
#[async_trait]
pub trait VercelTransport: Send + Sync {
    /// Sends `request` and hands back what the service said.
    ///
    /// A reply of `None` means no result was recovered. Delivery remains
    /// unknown and callers must not retry through another executor.
    ///
    /// # Errors
    ///
    /// Returns [`DevboxError`] when the controls stopped the run while it was
    /// still waiting for an answer.
    async fn send(&self, request: &VercelRequest, control: &DevboxControl) -> Result<Option<String>, DevboxError>;
}

/// The hosted sandbox, as a place commands can be handed to.
pub struct VercelSandbox<Transport> {
    transport: Transport,
    token: Option<VercelToken>,
    clock: Arc<dyn Clock>,
}

impl<Transport> VercelSandbox<Transport> {
    /// A sandbox reached through `transport`, signed with `token`.
    ///
    /// Without a token there is no sandbox to ask, which is an outcome the
    /// caller reads rather than a failure it handles.
    pub const fn new(transport: Transport, token: Option<VercelToken>, clock: Arc<dyn Clock>) -> Self {
        Self {
            transport,
            token,
            clock,
        }
    }

    fn now_ms(&self) -> i64 {
        i64::try_from(self.clock.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
}

#[async_trait]
impl<Transport: VercelTransport> DevboxProvider for VercelSandbox<Transport> {
    async fn execute(&self, command: &str, cwd: &str, control: &DevboxControl) -> Result<DevboxOutcome, DevboxError> {
        control.check(self.now_ms())?;
        let Some(token) = self.token.as_ref() else {
            return Ok(DevboxOutcome::NotThere);
        };

        let request = VercelRequest::new(token, command, cwd);
        let started = self.clock.elapsed();
        let Some(body) = self.transport.send(&request, control).await? else {
            return Err(DevboxError::DeliveryUnknown);
        };
        let duration_ms = elapsed_ms(started, self.clock.elapsed());

        parse_response(&body, Some(duration_ms)).map_or(Err(DevboxError::DeliveryUnknown), |result| {
            Ok(DevboxOutcome::Ran(result))
        })
    }
}

/// Putting a request on the wire, over whatever HTTP this host has.
///
/// Here the ceiling is a budget in the same race as the controls, and the loser is dropped
/// rather than drained, which is what a Rust future being dropped already means.
///
/// The ceiling and the run's own window are different answers on purpose. A
/// sandbox that did not answer within the ceiling is a request that did not get
/// through, which the caller answers by running the command here instead; a run
/// whose window closed is a run the caller has to stop.
pub struct HttpVercelTransport<Http> {
    http: Http,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    ceiling: Duration,
}

impl<Http> HttpVercelTransport<Http> {
    /// A transport that sends over `http` and waits on `timer`.
    pub const fn new(http: Http, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self {
            http,
            clock,
            timer,
            ceiling: HTTP_TIMEOUT,
        }
    }

    fn now_ms(&self) -> i64 {
        i64::try_from(self.clock.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
}

impl<Http: HttpTransport> HttpVercelTransport<Http> {
    /// One request and its answer, or nothing when it did not get through.
    ///
    /// Every way of not getting an answer reads the same here. A refused
    /// connection, a status that is not `200`, and a body that broke mid-stream
    /// all mean the sandbox did not run the command, and the caller's next move
    /// is the same for all three.
    async fn exchange(&self, request: &VercelRequest) -> Option<String> {
        let sent = HttpRequest::post_json(request.endpoint(), request.body().to_owned())
            .header("authorization", request.authorization())
            .unredirected();
        let response = self.http.send(sent).await.ok()?;
        if !response.is_success() {
            return None;
        }
        collect_reply(response.body, REPLY_LIMIT).await
    }
}

#[async_trait]
impl<Http: HttpTransport> VercelTransport for HttpVercelTransport<Http> {
    async fn send(&self, request: &VercelRequest, control: &DevboxControl) -> Result<Option<String>, DevboxError> {
        let watched = control.cancellation().cloned();
        let cancel = watched.clone().unwrap_or_else(CancelToken::new);
        let cancelled = match watched.as_ref() {
            Some(token) => Either::Left(cancellation(token, self.timer.as_ref())),
            None => Either::Right(pending()),
        };
        let deadline = match control.deadline().left_at(self.now_ms()) {
            Some(left) => Either::Left(self.timer.sleep(left)),
            None => Either::Right(pending()),
        };

        let answered = async {
            let exchange = pin!(self.exchange(request));
            let ceiling = pin!(self.timer.sleep(self.ceiling));
            match select(exchange, ceiling).await {
                Either::Left((reply, _)) => reply,
                Either::Right(((), _)) => None,
            }
        };

        run_bounded(&cancel, cancelled, deadline, answered)
            .await
            .map_err(|failure| match failure {
                BoundedFailure::Cancelled => DevboxError::Cancelled,
                BoundedFailure::TimedOut => DevboxError::TimedOut,
            })
    }
}

/// Reads at most `limit` bytes of a reply, or nothing if it broke mid-stream.
async fn collect_reply(mut body: BodyStream, limit: usize) -> Option<String> {
    let mut collected = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.ok()?;
        let room = limit.saturating_sub(collected.len());
        if room == 0 {
            break;
        }
        collected.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    Some(String::from_utf8_lossy(&collected).into_owned())
}

#[cfg(test)]
mod tests;
