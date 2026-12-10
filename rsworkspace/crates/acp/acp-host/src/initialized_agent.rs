use crate::client_claim::ClientClaim;
use crate::client_handshake::{ClientHandshake, ClientInitialize, Handshake, child_gone, unavailable};
use crate::constants::FALLBACK_PROTOCOL_VERSION;
use acp_nats::AgentHandler;
use agent_client_protocol::Result;
use agent_client_protocol::v1::schema::{
    ArchiveSessionRequest, ArchiveSessionResponse, AuthStatusRequest, AuthStatusResponse, AuthenticateRequest,
    AuthenticateResponse, CancelNotification, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
    DeleteSessionResponse, DisableProviderRequest, DisableProviderResponse, ExtNotification, ExtRequest, ExtResponse,
    ForkSessionRequest, ForkSessionResponse, InitializeRequest, InitializeResponse, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    LogoutRequest, LogoutResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    ResumeSessionRequest, ResumeSessionResponse, SessionOptionsRequest, SessionOptionsResponse, SessionStatusRequest,
    SessionStatusResponse, SetProviderRequest, SetProviderResponse, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse, SetSessionTitleRequest,
    SetSessionTitleResponse, StopReason, UnarchiveSessionRequest, UnarchiveSessionResponse,
};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// The host's child agent, served to its one client on NATS, with the
/// `initialize` handshake owned by the host.
///
/// The child must see the client's own `initialize`, exactly as sent: its
/// protocol version, capabilities, `clientInfo` and `_meta` are how the client
/// tells the agent what it offers (trogonai-agent reads the host tools it may call from
/// `clientCapabilities.libtrogonai`, a member the typed request would drop;
/// see [`ClientInitialize`]). But ACP
/// has a client send `initialize` once per connection, and the host's
/// connection to the child outlives any one client connection: the client may
/// restart and initialize again while the child keeps running. So:
///
/// - The first `initialize` this child sees is the client's, forwarded as sent,
///   and the client gets the child's real answer. It is remembered in the
///   [`ClientHandshake`], and every later child the host launches (after a
///   crash, say) is initialized with it before it serves anything.
/// - The same `initialize` again is answered from this child's reply, without
///   bothering the child.
/// - A different one (the client restarted with new capabilities, a new
///   version, or new `_meta`) is not sent to this child a second time: the
///   host relaunches the child, initializes the new one with it, and answers
///   with that child's reply. Several different ones at once cost a single
///   relaunch, with the newest params; the others fail at once as superseded
///   (see [`ClientHandshake`]).
/// - Any other request that reaches a child no client has initialized (the
///   host restarted and its client carried on without initializing again)
///   first initializes it with defaults at [`FALLBACK_PROTOCOL_VERSION`]; the
///   client's next `initialize` then relaunches it with the real parameters.
///
/// A second, different client is refused by the [`ClientClaim`] before
/// anything reaches the child: here for `initialize`, which names its client
/// in `clientInfo`. Other requests name the client in a NATS header, checked
/// at dispatch and again under the child lock before forwarding. An `initialize` the child answered
/// claims the host, and so does one that relaunches the child, as it asks for
/// the relaunch.
pub struct InitializedAgent<A> {
    inner: A,
    claim: Arc<ClientClaim>,
    handshake: Arc<ClientHandshake>,
    /// How this run's child was initialized, once it has been.
    child: Mutex<Option<Handshake>>,
    /// Cancelled once this run's serving has returned.
    run_over: CancellationToken,
}

impl<A> InitializedAgent<A> {
    /// `initialized` is the handshake the run already did with the child, if
    /// any; `run_over` is cancelled once the run's serving has returned.
    pub fn new(
        inner: A,
        initialized: Option<Handshake>,
        claim: Arc<ClientClaim>,
        handshake: Arc<ClientHandshake>,
        run_over: CancellationToken,
    ) -> Self {
        Self {
            inner,
            claim,
            handshake,
            child: Mutex::new(initialized),
            run_over,
        }
    }

    /// The claim this agent is served under, to gate the requests that do not
    /// pass through `initialize`.
    pub fn claim(&self) -> Arc<ClientClaim> {
        self.claim.clone()
    }
}

impl<A: AgentHandler + Send + Sync> InitializedAgent<A> {
    /// Admission, the claim and the decision to relaunch all happen under the
    /// child lock, so a client that waited on it while another client claimed
    /// the host is refused here, like any other second client, instead of
    /// relaunching the claiming client's child with its own `initialize`.
    async fn initialize_client(&self, args: ClientInitialize) -> Result<InitializeResponse> {
        let mut child = self.child.lock().await;
        match child.as_ref() {
            Some(done) if done.request == args => {
                self.claim.claim(args.typed()).inspect_err(warn_refused)?;
                Ok(done.response.clone())
            }
            Some(_) => {
                // Claimed before the relaunch is asked for: the relaunch
                // replaces the running child for this client, and a client
                // that loses the race must not replace it again.
                self.claim.claim(args.typed()).inspect_err(warn_refused)?;
                info!("the client initialized with different parameters; relaunching the agent with them");
                let pending = self.handshake.relaunch_with(args);
                drop(child);
                pending.answer().await
            }
            None => {
                self.claim.admit(args.typed()).inspect_err(warn_refused)?;
                // A child that goes away before answering refused nothing; the
                // client hears the agent is unavailable and asks again, by
                // which time the next child is up.
                let response = self
                    .inner
                    .initialize_raw(args.params().clone())
                    .await
                    .map_err(|error| {
                        if child_gone(&error) {
                            unavailable(format!("the agent went away before answering initialize: {error}"))
                        } else {
                            error
                        }
                    })?;
                info!(agent = ?response.agent_info, "agent initialized by the client");
                self.claim.claim(args.typed()).inspect_err(warn_refused)?;
                let done = Handshake {
                    request: args,
                    response: response.clone(),
                };
                self.handshake.initialized(&done);
                *child = Some(done);
                Ok(response)
            }
        }
    }

    /// Sends `call` to the child, initializing it first if no client has.
    ///
    /// A call the child went away during is not answered until this run's
    /// serving has returned: serving hands the command back for the next
    /// child meanwhile (see [`crate::supervisor::run_once`]), instead of
    /// answering it with the dead child's error.
    async fn forward<T>(&self, call: impl Future<Output = Result<T>>) -> Result<T> {
        let result = async {
            self.ready().await?;
            call.await
        }
        .await;
        if result.as_ref().is_err_and(child_gone) {
            self.run_over.cancelled().await;
        }
        result
    }

    /// Makes sure the child is initialized before it gets any other request.
    async fn ready(&self) -> Result<()> {
        let mut child = self.child.lock().await;
        // An initialize can claim the host while this request waits for the child.
        acp_nats_agent::ClientGate::admit_current_request(self.claim.as_ref())?;
        if child.is_none() {
            warn!(
                "a request reached the agent before any client initialized it; initializing it with defaults \
                 until the client initializes"
            );
            let request = ClientInitialize::from(InitializeRequest::new(FALLBACK_PROTOCOL_VERSION));
            let response = self.inner.initialize_raw(request.params().clone()).await?;
            *child = Some(Handshake { request, response });
        }
        Ok(())
    }
}

fn warn_refused(refusal: &agent_client_protocol::Error) {
    warn!(error = %refusal, "refused a second client's initialize");
}

#[async_trait::async_trait]
impl<A: AgentHandler + Send + Sync> AgentHandler for InitializedAgent<A> {
    async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse> {
        self.initialize_client(args.into()).await
    }

    async fn initialize_raw(&self, params: serde_json::Value) -> Result<InitializeResponse> {
        self.initialize_client(ClientInitialize::from_params(params)?).await
    }

    async fn auth_status(&self, args: AuthStatusRequest) -> Result<AuthStatusResponse> {
        self.forward(self.inner.auth_status(args)).await
    }

    async fn archive_session(&self, args: ArchiveSessionRequest) -> Result<ArchiveSessionResponse> {
        self.forward(self.inner.archive_session(args)).await
    }

    async fn unarchive_session(&self, args: UnarchiveSessionRequest) -> Result<UnarchiveSessionResponse> {
        self.forward(self.inner.unarchive_session(args)).await
    }

    async fn session_options(&self, args: SessionOptionsRequest) -> Result<SessionOptionsResponse> {
        self.forward(self.inner.session_options(args)).await
    }

    async fn session_status(&self, args: SessionStatusRequest) -> Result<SessionStatusResponse> {
        self.forward(self.inner.session_status(args)).await
    }

    async fn set_session_title(&self, args: SetSessionTitleRequest) -> Result<SetSessionTitleResponse> {
        self.forward(self.inner.set_session_title(args)).await
    }

    async fn authenticate(&self, args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        self.forward(self.inner.authenticate(args)).await
    }

    async fn logout(&self, args: LogoutRequest) -> Result<LogoutResponse> {
        self.forward(self.inner.logout(args)).await
    }

    async fn new_session(&self, args: NewSessionRequest) -> Result<NewSessionResponse> {
        self.forward(self.inner.new_session(args)).await
    }

    async fn load_session(&self, args: LoadSessionRequest) -> Result<LoadSessionResponse> {
        self.forward(self.inner.load_session(args)).await
    }

    /// A turn running when a hold is placed is cancelled. The child still
    /// ends it, so its session settles; a turn the child ends as cancelled
    /// is answered with the hold's error, one it finished anyway with its
    /// real answer.
    async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse> {
        let session_id = args.session_id.clone();
        let turn = self.forward(self.inner.prompt(args));
        tokio::pin!(turn);
        let held = tokio::select! {
            biased;
            result = &mut turn => return result,
            held = self.claim.hold().placed() => held,
        };
        warn!(session_id = %session_id, error = %held, "cancelling a running turn for a hold");
        if let Err(error) = self.inner.cancel(CancelNotification::new(session_id)).await {
            warn!(error = %error, "could not cancel a turn for a hold");
        }
        match turn.await? {
            response if response.stop_reason == StopReason::Cancelled => Err(held),
            response => Ok(response),
        }
    }

    async fn cancel(&self, args: CancelNotification) -> Result<()> {
        self.forward(self.inner.cancel(args)).await
    }

    async fn set_session_mode(&self, args: SetSessionModeRequest) -> Result<SetSessionModeResponse> {
        self.forward(self.inner.set_session_mode(args)).await
    }

    async fn set_session_config_option(
        &self,
        args: SetSessionConfigOptionRequest,
    ) -> Result<SetSessionConfigOptionResponse> {
        self.forward(self.inner.set_session_config_option(args)).await
    }

    async fn fork_session(&self, args: ForkSessionRequest) -> Result<ForkSessionResponse> {
        self.forward(self.inner.fork_session(args)).await
    }

    async fn resume_session(&self, args: ResumeSessionRequest) -> Result<ResumeSessionResponse> {
        self.forward(self.inner.resume_session(args)).await
    }

    async fn close_session(&self, args: CloseSessionRequest) -> Result<CloseSessionResponse> {
        self.forward(self.inner.close_session(args)).await
    }

    async fn delete_session(&self, args: DeleteSessionRequest) -> Result<DeleteSessionResponse> {
        self.forward(self.inner.delete_session(args)).await
    }

    async fn list_sessions(&self, args: ListSessionsRequest) -> Result<ListSessionsResponse> {
        self.forward(self.inner.list_sessions(args)).await
    }

    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
        self.forward(self.inner.ext_method(args)).await
    }

    async fn ext_notification(&self, args: ExtNotification) -> Result<()> {
        self.forward(self.inner.ext_notification(args)).await
    }

    async fn list_providers(&self, args: ListProvidersRequest) -> Result<ListProvidersResponse> {
        self.forward(self.inner.list_providers(args)).await
    }

    async fn set_provider(&self, args: SetProviderRequest) -> Result<SetProviderResponse> {
        self.forward(self.inner.set_provider(args)).await
    }

    async fn disable_provider(&self, args: DisableProviderRequest) -> Result<DisableProviderResponse> {
        self.forward(self.inner.disable_provider(args)).await
    }
}

#[cfg(test)]
mod tests;
