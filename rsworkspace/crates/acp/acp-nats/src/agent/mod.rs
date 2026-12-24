//! The bridge: an [`AgentHandler`] that forwards every ACP agent method over NATS.
//!
//! Global methods are core NATS request/reply; session commands go through
//! the `COMMANDS` stream and their answers come back on `RESPONSES` (see
//! [`js_request`]). Every method records `acp.requests` with its name.

pub(crate) mod js_request;
#[cfg(test)]
mod schema_1_15_tests;
#[cfg(test)]
mod schema_1_19_tests;
#[cfg(test)]
pub(crate) mod test_support;

use std::sync::Mutex;

use agent_client_protocol::v1::schema::{
    ArchiveSessionRequest, ArchiveSessionResponse, AuthStatusRequest, AuthStatusResponse, AuthenticateRequest,
    AuthenticateResponse, CancelNotification, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, DisableProviderRequest, DisableProviderResponse, ExtNotification, ExtRequest, ExtResponse,
    ForkSessionRequest, ForkSessionResponse, InitializeRequest, InitializeResponse, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    LogoutRequest, LogoutResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    QuotaStatusRequest, QuotaStatusResponse, ResumeSessionRequest, ResumeSessionResponse, SessionId,
    SessionOptionsRequest, SessionOptionsResponse, SessionStatusRequest, SessionStatusResponse, SetProviderRequest,
    SetProviderResponse, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest,
    SetSessionModeResponse, SetSessionTitleRequest, SetSessionTitleResponse, UnarchiveSessionRequest,
    UnarchiveSessionResponse,
};
use agent_client_protocol::{Error, ErrorCode, Result};
use opentelemetry::metrics::Meter;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;
use tracing::{Span, info, instrument, warn};
use trogon_nats::jetstream::{JetStreamGetStream, JetStreamPublisher, JsMessageOf, JsRequestMessage};
use trogon_semconv::attribute::{NEW_SESSION_ID, SESSION_ID};
use trogon_semconv::span::{
    ACP_AUTHENTICATE, ACP_EXT, ACP_EXT_NOTIFICATION, ACP_INITIALIZE, ACP_LOGOUT, ACP_PROVIDERS_DISABLE,
    ACP_PROVIDERS_LIST, ACP_PROVIDERS_SET, ACP_SESSION_CANCEL, ACP_SESSION_CLOSE, ACP_SESSION_DELETE, ACP_SESSION_FORK,
    ACP_SESSION_LIST, ACP_SESSION_LOAD, ACP_SESSION_NEW, ACP_SESSION_PROMPT, ACP_SESSION_RESUME,
    ACP_SESSION_SET_CONFIG_OPTION, ACP_SESSION_SET_MODE,
};
use trogon_std::time::GetElapsed;

use crate::acp_prefix::AcpPrefix;
use crate::agent_handler::AgentHandler;
use crate::client_identity::{ClientIdentity, ClientStamped};
use crate::config::Config;
use crate::constants::SESSION_READY_DELAY;
use crate::error::map_nats_error;
use crate::ext_method_name::ExtMethodName;
use crate::metrics::Metrics;
use crate::nats::jsonrpc::{JsonRpcRequestError, jsonrpc_request_with_timeout};
use crate::nats::{
    ExtSessionReady, FlushClient, FlushPolicy, GlobalAgentMethod, PublishClient, PublishOptions, RequestClient,
    RetryPolicy, SessionAgentMethod, SubscribeClient, responses,
};
use crate::req_id::ReqId;
use crate::session_id::AcpSessionId;
use crate::update_feed_handle::UpdateFeedHandle;
use crate::wire::encode_notification;
use js_request::{JsRequestError, publish_and_await};

pub struct Bridge<N, C: GetElapsed, J> {
    /// Both clients stamp the requesting client's name on what they send; see
    /// [`crate::client_identity`].
    pub(crate) nats: ClientStamped<N>,
    pub(crate) js: ClientStamped<J>,
    pub(crate) client: ClientIdentity,
    pub(crate) clock: C,
    pub(crate) config: Config,
    pub(crate) metrics: Metrics,
    pub(crate) background_tasks: Mutex<Vec<JoinHandle<()>>>,
    /// The `session/update` feed [`crate::client::run`] reads, while it runs.
    pub(crate) update_feed: Mutex<Option<UpdateFeedHandle>>,
}

impl<N, C: GetElapsed, J> Bridge<N, C, J> {
    pub fn new(nats: N, js: J, clock: C, meter: &Meter, config: Config) -> Self {
        let client = ClientIdentity::default();
        Self {
            nats: ClientStamped::new(nats, client.clone()),
            js: ClientStamped::new(js, client.clone()),
            client,
            clock,
            config,
            metrics: Metrics::new(meter),
            background_tasks: Mutex::new(Vec::new()),
            update_feed: Mutex::new(None),
        }
    }

    /// Waits until the client has been handed every `session/update` stored
    /// for `session_id` so far, when a client proxy is reading them. See
    /// [`UpdateFeedHandle::caught_up`].
    async fn updates_caught_up(&self, session_id: &AcpSessionId) {
        let feed = self
            .update_feed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(feed) = feed {
            feed.caught_up(session_id).await;
        }
    }

    fn spawn_background(&self, task: JoinHandle<()>) {
        self.background_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task);
    }

    pub async fn drain_background_tasks(&self) {
        let tasks: Vec<_> = self
            .background_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        for task in tasks {
            let _ = task.await;
        }
    }

    fn record(&self, method: &'static str, start: C::Instant, success: bool) {
        self.metrics
            .record_request(method, self.clock.elapsed(start).as_secs_f64(), success);
    }

    fn ext_name(&self, method: &'static str, start: C::Instant, name: &str) -> Result<ExtMethodName> {
        ExtMethodName::new(name).map_err(|e| {
            self.record(method, start, false);
            self.metrics.record_error(method, "invalid_method_name");
            Error::new(ErrorCode::INVALID_PARAMS, format!("Invalid method name: {e}"))
        })
    }
}

impl<N: RequestClient, C: GetElapsed, J> Bridge<N, C, J> {
    /// A global method: core NATS request/reply on `subject`.
    async fn call<Res: DeserializeOwned>(
        &self,
        metric: &'static str,
        method: GlobalAgentMethod,
        args: &impl Serialize,
    ) -> Result<Res> {
        self.call_from(self.clock.now(), metric, method, args).await
    }

    /// [`Self::call`], timed from `start`.
    async fn call_from<Res: DeserializeOwned>(
        &self,
        start: C::Instant,
        metric: &'static str,
        method: GlobalAgentMethod,
        args: &impl Serialize,
    ) -> Result<Res> {
        let (subject, timeout) = (method.subject(&self.config.acp_prefix), self.config.operation_timeout);
        info!(method = method.protocol_method(), "ACP request");
        let result =
            match jsonrpc_request_with_timeout(&self.nats, &subject, method.protocol_method(), args, timeout).await {
                Ok(response) => Ok(response),
                Err(JsonRpcRequestError::Agent(error)) => Err(error),
                Err(JsonRpcRequestError::Wire(_)) => {
                    Err(Error::new(ErrorCode::INTERNAL_ERROR, "Invalid response from agent"))
                }
                Err(JsonRpcRequestError::Nats(error)) => Err(map_nats_error(error)),
            };
        self.record(metric, start, result.is_ok());
        result
    }
}

impl<N: PublishClient + FlushClient, C: GetElapsed, J> Bridge<N, C, J> {
    /// Publishes `session.ready` for a session the client now knows about, so
    /// the agent may start sending it notifications (see [`ExtSessionReady`]).
    fn schedule_session_ready(&self, session_id: SessionId) {
        let nats = self.nats.clone();
        let prefix = self.config.acp_prefix.clone();
        let metrics = self.metrics.clone();
        let handle = tokio::spawn(async move {
            publish_session_ready(&nats, &prefix, &session_id, &metrics).await;
        });
        self.spawn_background(handle);
    }
}

async fn publish_session_ready<N: PublishClient + FlushClient>(
    nats: &N,
    prefix: &AcpPrefix,
    session_id: &SessionId,
    metrics: &Metrics,
) {
    tokio::time::sleep(SESSION_READY_DELAY).await;

    let acp_session_id = match AcpSessionId::new(session_id.to_string()) {
        Ok(id) => id,
        Err(e) => {
            warn!(session_id = %session_id, error = %e, "Invalid session ID from backend, skipping session.ready");
            metrics.record_error("session_ready", "invalid_session_id");
            return;
        }
    };
    let subject = responses::ExtReadySubject::new(prefix, &acp_session_id);
    info!(session_id = %session_id, subject = %subject, "Publishing session.ready");
    let options = PublishOptions::builder()
        .publish_retry_policy(RetryPolicy::standard())
        .flush_policy(FlushPolicy::standard())
        .build();
    match trogon_nats::publish(
        nats,
        &subject.to_string(),
        &ExtSessionReady::new(session_id.clone()),
        options,
    )
    .await
    {
        Ok(()) => info!(session_id = %session_id, "Published session.ready"),
        Err(e) => {
            warn!(error = %e, session_id = %session_id, "Failed to publish session.ready");
            metrics.record_error("session_ready", "session_ready_publish_failed");
        }
    }
}

impl<N: RequestClient + PublishClient + FlushClient, C: GetElapsed, J: JetStreamPublisher + JetStreamGetStream>
    Bridge<N, C, J>
where
    JsMessageOf<J>: JsRequestMessage,
{
    /// A session command: stored in `COMMANDS`, answered on `RESPONSES`.
    async fn command<Res: DeserializeOwned>(
        &self,
        metric: &'static str,
        method: SessionAgentMethod,
        session_id: &SessionId,
        args: &impl Serialize,
    ) -> Result<Res> {
        let start = self.clock.now();
        info!(%session_id, method = method.protocol_method(), "ACP session request");
        let session_id = AcpSessionId::try_from(session_id).map_err(|e| {
            self.metrics.record_error("session_validate", "invalid_session_id");
            Error::new(ErrorCode::INVALID_PARAMS, format!("Invalid session ID: {e}"))
        })?;
        let (prefix, timeout) = (&self.config.acp_prefix, self.config.operation_timeout);
        let result = publish_and_await(&self.js, &method, args, prefix, &session_id, &ReqId::new(), timeout)
            .await
            .map_err(|e| e.into_error("request timed out waiting for runner"));
        if result.is_ok() {
            // A session command may send `session/update`s before it answers (a
            // load replays the history); the client sees them first.
            self.updates_caught_up(&session_id).await;
        }
        self.record(metric, start, result.is_ok());
        result
    }
}

#[async_trait::async_trait]
impl<
    N: RequestClient + PublishClient + SubscribeClient + FlushClient + Sync,
    C: GetElapsed + Sync,
    J: JetStreamPublisher + JetStreamGetStream + Sync,
> AgentHandler for Bridge<N, C, J>
where
    JsMessageOf<J>: JsRequestMessage,
    C::Instant: Send,
{
    async fn auth_status(&self, args: AuthStatusRequest) -> Result<AuthStatusResponse> {
        self.call("auth_status", GlobalAgentMethod::AuthStatus, &args).await
    }

    async fn quota_status(&self, args: QuotaStatusRequest) -> Result<QuotaStatusResponse> {
        self.call("quota_status", GlobalAgentMethod::QuotaStatus, &args).await
    }

    async fn archive_session(&self, args: ArchiveSessionRequest) -> Result<ArchiveSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Archive);
        self.command("archive_session", method, id, &args).await
    }

    async fn unarchive_session(&self, args: UnarchiveSessionRequest) -> Result<UnarchiveSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Unarchive);
        self.command("unarchive_session", method, id, &args).await
    }

    async fn session_status(&self, args: SessionStatusRequest) -> Result<SessionStatusResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Status);
        self.command("session_status", method, id, &args).await
    }

    async fn session_options(&self, args: SessionOptionsRequest) -> Result<SessionOptionsResponse> {
        self.call("session_options", GlobalAgentMethod::SessionOptions, &args)
            .await
    }

    async fn set_session_title(&self, args: SetSessionTitleRequest) -> Result<SetSessionTitleResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::SetTitle);
        self.command("set_session_title", method, id, &args).await
    }

    #[instrument(name = ACP_INITIALIZE, skip_all, fields(protocol_version = ?args.protocol_version))]
    async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse> {
        let start = self.clock.now();
        let client_name = args.client_info.as_ref().map_or("unknown", |c| c.name.as_str());
        info!(client = %client_name, "Initialize request");
        // Before the request goes out, so the initialize itself carries the name:
        // an agent side that refuses this client then refuses every later request
        // from it as well, not just the initialize.
        self.client
            .set(args.client_info.as_ref().map(|info| info.name.as_str()));
        self.call_from(start, "initialize", GlobalAgentMethod::Initialize, &args)
            .await
    }

    #[instrument(name = ACP_AUTHENTICATE, skip_all, fields(method_id = %args.method_id))]
    async fn authenticate(&self, args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        self.call("authenticate", GlobalAgentMethod::Authenticate, &args).await
    }

    #[instrument(name = ACP_LOGOUT, skip_all)]
    async fn logout(&self, args: LogoutRequest) -> Result<LogoutResponse> {
        self.call("logout", GlobalAgentMethod::Logout, &args).await
    }

    #[instrument(
        name = ACP_SESSION_NEW,
        skip_all,
        fields(cwd = ?args.cwd, mcp_servers = args.mcp_servers.len(), session_id = tracing::field::Empty)
    )]
    async fn new_session(&self, args: NewSessionRequest) -> Result<NewSessionResponse> {
        let result: Result<NewSessionResponse> = self.call("new_session", GlobalAgentMethod::SessionNew, &args).await;
        if let Ok(response) = &result {
            Span::current().record(SESSION_ID, response.session_id.to_string().as_str());
            info!(session_id = %response.session_id, "Session created");
            self.schedule_session_ready(response.session_id.clone());
        }
        result
    }

    #[instrument(name = ACP_SESSION_LOAD, skip_all, fields(session_id = %args.session_id))]
    async fn load_session(&self, args: LoadSessionRequest) -> Result<LoadSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Load);
        let result = self.command("load_session", method, id, &args).await;
        if result.is_ok() {
            self.schedule_session_ready(args.session_id.clone());
        }
        result
    }

    #[instrument(name = ACP_SESSION_SET_MODE, skip_all, fields(session_id = %args.session_id, mode_id = %args.mode_id))]
    async fn set_session_mode(&self, args: SetSessionModeRequest) -> Result<SetSessionModeResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::SetMode);
        self.command("set_session_mode", method, id, &args).await
    }

    #[instrument(name = ACP_SESSION_PROMPT, skip_all, fields(session_id = %args.session_id))]
    async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse> {
        let start = self.clock.now();
        let session_id = AcpSessionId::try_from(&args.session_id).map_err(|_| {
            self.metrics.record_error("prompt", "invalid_session_id");
            Error::new(ErrorCode::INVALID_PARAMS, "Invalid session ID")
        })?;
        let prefix = &self.config.acp_prefix;
        // Mid-prompt `session/update` progress is not consumed here: it is a
        // client-directed notification and reaches the local client through the
        // client-op proxy's update feed, which covers every operation rather than
        // just prompts. The answer waits for that feed instead.
        let result = publish_and_await(
            &self.js,
            &SessionAgentMethod::Prompt,
            &args,
            prefix,
            &session_id,
            &ReqId::new(),
            self.config.prompt_timeout,
        )
        .await
        .map_err(|e| {
            match &e {
                JsRequestError::BadPayload => self.metrics.record_error("prompt", "bad_response_payload"),
                JsRequestError::TimedOut { .. } => self.metrics.record_error("prompt", "prompt_timeout"),
                JsRequestError::Rejected(_) => {}
            }
            e.into_error("prompt timed out waiting for runner")
        });
        if result.is_ok() {
            self.updates_caught_up(&session_id).await;
        }
        self.record("prompt", start, result.is_ok());
        result
    }

    /// Publishes the cancellation to the backend (fire-and-forget). The backend
    /// owns session state and answers the in-flight prompt with `stopReason:
    /// cancelled`. A publish failure is logged and recorded, never returned.
    #[instrument(name = ACP_SESSION_CANCEL, skip_all, fields(session_id = %args.session_id))]
    async fn cancel(&self, args: CancelNotification) -> Result<()> {
        let start = self.clock.now();
        let session_id = AcpSessionId::try_from(&args.session_id).map_err(|e| {
            self.record("cancel", start, false);
            self.metrics.record_error("cancel", "invalid_session_id");
            Error::new(ErrorCode::INVALID_PARAMS, format!("Invalid session ID: {e}"))
        })?;
        let method = SessionAgentMethod::Cancel;
        let subject = method.subject(&self.config.acp_prefix, &session_id);
        // One try each at the publish and the flush: a late cancel is no use.
        let once = RetryPolicy::no_retries();
        let failed = |e: String| trogon_nats::PublishOperationError(e);
        let published = match encode_notification(method.protocol_method(), &args) {
            Ok(encoded) => {
                let publish = || async {
                    let (headers, body) = (encoded.headers.clone(), encoded.body.clone());
                    self.nats
                        .publish_with_headers(subject.clone(), headers, body)
                        .await
                        .map_err(|e| failed(e.to_string()))
                };
                let flush = || async { self.nats.flush().await.map_err(|e| failed(e.to_string())) };
                match once.execute(publish, "publish", &subject).await {
                    Ok(()) => once.execute(flush, "flush", &subject).await,
                    Err(e) => Err(e),
                }
            }
            Err(error) => Err(trogon_nats::NatsError::Other(format!("encode cancel: {error}"))),
        };
        if let Err(error) = &published {
            warn!(session_id = %args.session_id, error = %error, "Failed to publish cancel notification to backend");
            self.metrics.record_error("cancel", "cancel_publish_failed");
        }
        self.record("cancel", start, published.is_ok());
        Ok(())
    }

    #[instrument(name = ACP_SESSION_LIST, skip_all)]
    async fn list_sessions(&self, args: ListSessionsRequest) -> Result<ListSessionsResponse> {
        self.call("list_sessions", GlobalAgentMethod::SessionList, &args).await
    }

    #[instrument(
        name = ACP_SESSION_SET_CONFIG_OPTION,
        skip_all,
        fields(session_id = %args.session_id, config_id = %args.config_id)
    )]
    async fn set_session_config_option(
        &self,
        args: SetSessionConfigOptionRequest,
    ) -> Result<SetSessionConfigOptionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::SetConfigOption);
        self.command("set_session_config_option", method, id, &args).await
    }

    #[instrument(
        name = ACP_SESSION_FORK,
        skip_all,
        fields(session_id = %args.session_id, new_session_id = tracing::field::Empty)
    )]
    async fn fork_session(&self, args: ForkSessionRequest) -> Result<ForkSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Fork);
        let result: Result<ForkSessionResponse> = self.command("fork_session", method, id, &args).await;
        if let Ok(response) = &result {
            Span::current().record(NEW_SESSION_ID, response.session_id.to_string().as_str());
            info!(new_session_id = %response.session_id, "Session forked");
            self.schedule_session_ready(response.session_id.clone());
        }
        result
    }

    #[instrument(name = ACP_SESSION_RESUME, skip_all, fields(session_id = %args.session_id))]
    async fn resume_session(&self, args: ResumeSessionRequest) -> Result<ResumeSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Resume);
        let result = self.command("resume_session", method, id, &args).await;
        if result.is_ok() {
            self.schedule_session_ready(args.session_id.clone());
        }
        result
    }

    #[instrument(name = ACP_SESSION_CLOSE, skip_all, fields(session_id = %args.session_id))]
    async fn close_session(&self, args: CloseSessionRequest) -> Result<CloseSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Close);
        self.command("close_session", method, id, &args).await
    }

    #[instrument(name = ACP_SESSION_DELETE, skip_all, fields(session_id = %args.session_id))]
    async fn delete_session(&self, args: DeleteSessionRequest) -> Result<DeleteSessionResponse> {
        let (id, method) = (&args.session_id, SessionAgentMethod::Delete);
        self.command("delete_session", method, id, &args).await
    }

    #[instrument(name = ACP_EXT, skip_all, fields(method = %args.method))]
    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
        let start = self.clock.now();
        let name = self.ext_name("ext_method", start, &args.method)?;
        self.call_from(start, "ext_method", GlobalAgentMethod::Ext(name), &args)
            .await
    }

    /// Publishes the notification (fire-and-forget); payload size and other
    /// validation are left to NATS. A publish failure is logged and recorded,
    /// never returned.
    #[instrument(name = ACP_EXT_NOTIFICATION, skip_all, fields(method = %args.method))]
    async fn ext_notification(&self, args: ExtNotification) -> Result<()> {
        let start = self.clock.now();
        let name = self.ext_name("ext_notification", start, &args.method)?;
        let subject = GlobalAgentMethod::Ext(name).subject(&self.config.acp_prefix);
        let options = PublishOptions::builder()
            .flush_policy(FlushPolicy::no_retries())
            .build();
        if let Err(error) = trogon_nats::publish(&self.nats, &subject, &args, options).await {
            warn!(method = %args.method, error = %error, "Failed to publish ext_notification to backend");
            self.metrics
                .record_error("ext_notification", "ext_notification_publish_failed");
        }
        self.record("ext_notification", start, true);
        Ok(())
    }

    #[instrument(name = ACP_PROVIDERS_LIST, skip_all)]
    async fn list_providers(&self, args: ListProvidersRequest) -> Result<ListProvidersResponse> {
        self.call("list_providers", GlobalAgentMethod::ProvidersList, &args)
            .await
    }

    #[instrument(name = ACP_PROVIDERS_SET, skip_all)]
    async fn set_provider(&self, args: SetProviderRequest) -> Result<SetProviderResponse> {
        self.call("set_provider", GlobalAgentMethod::ProvidersSet, &args).await
    }

    #[instrument(name = ACP_PROVIDERS_DISABLE, skip_all)]
    async fn disable_provider(&self, args: DisableProviderRequest) -> Result<DisableProviderResponse> {
        self.call("disable_provider", GlobalAgentMethod::ProvidersDisable, &args)
            .await
    }
}

#[cfg(test)]
mod tests;
