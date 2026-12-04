use std::sync::Mutex;

use crate::agent_handler::AgentHandler;
use crate::client_identity::{ClientIdentity, ClientStamped};
use crate::config::Config;
use crate::nats::{
    self, ExtSessionReady, FlushClient, FlushPolicy, PublishClient, PublishOptions, RequestClient, RetryPolicy,
    SubscribeClient, responses,
};
use crate::telemetry::metrics::Metrics;
use agent_client_protocol::Result;
use agent_client_protocol::v1::schema::{
    ArchiveSessionRequest, ArchiveSessionResponse, AuthStatusRequest, AuthStatusResponse, AuthenticateRequest,
    AuthenticateResponse, CancelNotification, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, DisableProviderRequest, DisableProviderResponse, ExtNotification, ExtRequest, ExtResponse,
    ForkSessionRequest, ForkSessionResponse, InitializeRequest, InitializeResponse, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    LogoutRequest, LogoutResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    ResumeSessionRequest, ResumeSessionResponse, SessionId, SessionOptionsRequest, SessionOptionsResponse,
    SessionStatusRequest, SessionStatusResponse, SetProviderRequest, SetProviderResponse,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse,
    SetSessionTitleRequest, SetSessionTitleResponse, UnarchiveSessionRequest, UnarchiveSessionResponse,
};
use opentelemetry::metrics::Meter;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use trogon_nats::jetstream::{JetStreamGetStream, JetStreamPublisher, JsRequestMessage};
use trogon_std::time::GetElapsed;

use super::{
    archive_session, auth_status, authenticate, cancel, close_session, delete_session, ext_method, ext_notification,
    fork_session, initialize, js_request, list_sessions, load_session, logout, new_session, prompt, providers_disable,
    providers_list, providers_set, resume_session, session_options, session_status, set_session_config_option,
    set_session_mode, set_session_title, unarchive_session,
};

use crate::client::update_feed::UpdateFeedHandle;
use crate::constants::SESSION_READY_DELAY;
use crate::session_id::AcpSessionId;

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

    pub(crate) fn nats(&self) -> &ClientStamped<N> {
        &self.nats
    }

    pub(crate) fn js(&self) -> &ClientStamped<J> {
        &self.js
    }

    /// Waits until the client has been handed every `session/update` stored
    /// for `session_id` so far, when a client proxy is reading them. See
    /// [`UpdateFeedHandle::caught_up`].
    pub(crate) async fn updates_caught_up(&self, session_id: &AcpSessionId) {
        let feed = self
            .update_feed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(feed) = feed {
            feed.caught_up(session_id).await;
        }
    }

    pub(crate) fn spawn_background(&self, task: JoinHandle<()>) {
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
}

impl<N: PublishClient + FlushClient + Clone + Send + 'static, C: GetElapsed, J> Bridge<N, C, J> {
    pub(crate) fn schedule_session_ready(&self, session_id: SessionId) {
        let nats = self.nats.clone();
        let prefix = self.config.acp_prefix_ref().clone();
        let metrics = self.metrics.clone();
        let handle = tokio::spawn(async move {
            publish_session_ready(&nats, &prefix, &session_id, &metrics).await;
        });
        self.spawn_background(handle);
    }
}

async fn publish_session_ready<N: PublishClient + FlushClient>(
    nats: &N,
    prefix: &crate::acp_prefix::AcpPrefix,
    session_id: &SessionId,
    metrics: &Metrics,
) {
    tokio::time::sleep(SESSION_READY_DELAY).await;

    let acp_session_id = match crate::session_id::AcpSessionId::new(session_id.to_string()) {
        Ok(id) => id,
        Err(e) => {
            warn!(session_id = %session_id, error = %e, "Invalid session ID from backend, skipping session.ready");
            metrics.record_error("session_ready", "invalid_session_id");
            return;
        }
    };
    let subject = responses::ExtReadySubject::new(prefix, &acp_session_id);
    info!(session_id = %session_id, subject = %subject, "Publishing session.ready");

    let message = ExtSessionReady::new(session_id.clone());

    let options = PublishOptions::builder()
        .publish_retry_policy(RetryPolicy::standard())
        .flush_policy(FlushPolicy::standard())
        .build();

    if let Err(e) = nats::publish(nats, &subject, &message, options).await {
        warn!(
            error = %e,
            session_id = %session_id,
            "Failed to publish session.ready"
        );
        metrics.record_error("session_ready", "session_ready_publish_failed");
    } else {
        info!(session_id = %session_id, "Published session.ready");
    }
}

impl<N: RequestClient + PublishClient + FlushClient, C: GetElapsed, J: JetStreamPublisher + JetStreamGetStream>
    Bridge<N, C, J>
where
    trogon_nats::jetstream::JsMessageOf<J>: JsRequestMessage,
{
    pub(crate) async fn session_request<Req, Res>(
        &self,
        subject: &impl crate::nats::markers::SessionCommand,
        method: &str,
        args: &Req,
        session_id: &crate::session_id::AcpSessionId,
    ) -> Result<Res>
    where
        Req: serde::Serialize,
        Res: serde::de::DeserializeOwned,
    {
        let subject_str = subject.to_string();
        let req_id = crate::req_id::ReqId::new();
        let response = js_request::js_request::<ClientStamped<J>, _, Res>(
            self.js(),
            &subject_str,
            method,
            args,
            self.config.acp_prefix_ref(),
            session_id,
            &req_id,
            self.config.operation_timeout,
        )
        .await?;
        // A session command may send `session/update`s before it answers (a
        // load replays the history); the client sees them first.
        self.updates_caught_up(session_id).await;
        Ok(response)
    }
}

#[async_trait::async_trait]
impl<
    N: RequestClient + PublishClient + SubscribeClient + FlushClient + Sync,
    C: GetElapsed + Sync,
    J: JetStreamPublisher + JetStreamGetStream + Sync,
> AgentHandler for Bridge<N, C, J>
where
    trogon_nats::jetstream::JsMessageOf<J>: JsRequestMessage,
    C::Instant: Send,
{
    async fn auth_status(&self, args: AuthStatusRequest) -> Result<AuthStatusResponse> {
        auth_status::handle(self, args).await
    }

    async fn archive_session(&self, args: ArchiveSessionRequest) -> Result<ArchiveSessionResponse> {
        archive_session::handle(self, args).await
    }

    async fn unarchive_session(&self, args: UnarchiveSessionRequest) -> Result<UnarchiveSessionResponse> {
        unarchive_session::handle(self, args).await
    }

    async fn session_status(&self, args: SessionStatusRequest) -> Result<SessionStatusResponse> {
        session_status::handle(self, args).await
    }

    async fn session_options(&self, args: SessionOptionsRequest) -> Result<SessionOptionsResponse> {
        session_options::handle(self, args).await
    }

    async fn set_session_title(&self, args: SetSessionTitleRequest) -> Result<SetSessionTitleResponse> {
        set_session_title::handle(self, args).await
    }

    async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse> {
        initialize::handle(self, args).await
    }

    async fn authenticate(&self, args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        authenticate::handle(self, args).await
    }

    async fn logout(&self, args: LogoutRequest) -> Result<LogoutResponse> {
        logout::handle(self, args).await
    }

    async fn new_session(&self, args: NewSessionRequest) -> Result<NewSessionResponse> {
        new_session::handle(self, args).await
    }

    async fn load_session(&self, args: LoadSessionRequest) -> Result<LoadSessionResponse> {
        load_session::handle(self, args).await
    }

    async fn set_session_mode(&self, args: SetSessionModeRequest) -> Result<SetSessionModeResponse> {
        set_session_mode::handle(self, args).await
    }

    async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse> {
        prompt::handle(self, args).await
    }

    async fn cancel(&self, args: CancelNotification) -> Result<()> {
        cancel::handle(self, args).await
    }

    async fn list_sessions(&self, args: ListSessionsRequest) -> Result<ListSessionsResponse> {
        list_sessions::handle(self, args).await
    }

    async fn set_session_config_option(
        &self,
        args: SetSessionConfigOptionRequest,
    ) -> Result<SetSessionConfigOptionResponse> {
        set_session_config_option::handle(self, args).await
    }

    async fn fork_session(&self, args: ForkSessionRequest) -> Result<ForkSessionResponse> {
        fork_session::handle(self, args).await
    }

    async fn resume_session(&self, args: ResumeSessionRequest) -> Result<ResumeSessionResponse> {
        resume_session::handle(self, args).await
    }

    async fn close_session(&self, args: CloseSessionRequest) -> Result<CloseSessionResponse> {
        close_session::handle(self, args).await
    }

    async fn delete_session(&self, args: DeleteSessionRequest) -> Result<DeleteSessionResponse> {
        delete_session::handle(self, args).await
    }

    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
        ext_method::handle(self, args).await
    }

    async fn ext_notification(&self, args: ExtNotification) -> Result<()> {
        ext_notification::handle(self, args).await
    }

    async fn list_providers(&self, args: ListProvidersRequest) -> Result<ListProvidersResponse> {
        providers_list::handle(self, args).await
    }

    async fn set_provider(&self, args: SetProviderRequest) -> Result<SetProviderResponse> {
        providers_set::handle(self, args).await
    }

    async fn disable_provider(&self, args: DisableProviderRequest) -> Result<DisableProviderResponse> {
        providers_disable::handle(self, args).await
    }
}
