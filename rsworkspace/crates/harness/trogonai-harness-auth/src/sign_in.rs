//! Signing in, and what it looks like while it is happening.

use trogonai_harness_host::{CancelToken, Clock, Environment, Tracer, trace_log};
use trogonai_harness_types::UnixMillis;

use crate::oauth::{
    DEFAULT_SCOPE, DeviceAuthorization, Metadata, OAuthError, TokenSet, discover, expiry_timestamp,
    missing_granted_scope, request_device_authorization,
};
use crate::poll::{BrowserPrompt, DevicePoll, PollError, PollSeams, poll_for_token};
use crate::session::{
    DEFAULT_CLIENT_ID, E2eOverrideError, Session, configured_client_id, configured_issuer_url, validate_e2e_endpoint,
};
use crate::session_store::{SessionStore, StoreError};
pub use crate::teams::Team;
use crate::teams::{TeamSelection, fetch_teams};
use crate::transport::OAuthTransport;

/// How far a sign-in has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SignInState {
    /// Nobody has started one.
    #[default]
    Idle,
    /// Waiting for the person to finish on the other screen.
    Polling,
    /// The person came back signed in.
    Succeeded,
    /// It ended without a credential.
    Failed,
    /// The person stopped it.
    Cancelled,
}

/// What a person is shown while a sign-in is in flight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignInSnapshot {
    /// How far it has got.
    state: SignInState,
    /// Where the person goes to approve it.
    verification_uri: String,
    /// The same place with the code already in it, when the provider offers one.
    verification_uri_complete: Option<String>,
    /// The code the person types if they went to the plain address.
    user_code: String,
    /// Whether this flow accepts a code typed on this screen.
    accepts_manual_code: bool,
    /// Which provider the screen is for, when it is not the device flow's own.
    provider_label: Option<String>,
}

impl SignInSnapshot {
    /// A sign-in for this provider that has not reached the browser yet.
    #[must_use]
    pub fn starting(provider_label: impl Into<String>) -> Self {
        Self {
            provider_label: Some(provider_label.into()),
            ..Self::default()
        }
    }

    /// A sign-in for this provider waiting on the person at this address,
    /// with no code to type.
    #[must_use]
    pub fn awaiting_browser(provider_label: impl Into<String>, authorize_uri: impl Into<String>) -> Self {
        Self {
            state: SignInState::Polling,
            verification_uri: authorize_uri.into(),
            provider_label: Some(provider_label.into()),
            ..Self::default()
        }
    }

    /// Which provider the screen is for.
    #[must_use]
    pub fn provider_label(&self) -> &str {
        self.provider_label.as_deref().unwrap_or("Vercel")
    }

    /// A sign-in waiting on the person, at these addresses.
    #[must_use]
    pub fn polling(verification_uri: impl Into<String>, user_code: impl Into<String>) -> Self {
        Self {
            state: SignInState::Polling,
            verification_uri: verification_uri.into(),
            verification_uri_complete: None,
            user_code: user_code.into(),
            accepts_manual_code: false,
            provider_label: None,
        }
    }

    /// The same sign-in, with the address that carries the code.
    #[must_use]
    pub fn with_complete_uri(mut self, uri: impl Into<String>) -> Self {
        self.verification_uri_complete = Some(uri.into());
        self
    }

    /// The same sign-in, having ended this way.
    #[must_use]
    pub const fn finished(mut self, state: SignInState) -> Self {
        self.state = state;
        self
    }

    /// How far it has got.
    #[must_use]
    pub const fn state(&self) -> SignInState {
        self.state
    }

    /// Where the person goes to approve it.
    #[must_use]
    pub fn verification_uri(&self) -> &str {
        &self.verification_uri
    }

    /// The address that already carries the code, when there is one.
    #[must_use]
    pub fn verification_uri_complete(&self) -> Option<&str> {
        self.verification_uri_complete.as_deref()
    }

    /// The code the person types if they went to the plain address.
    #[must_use]
    pub fn user_code(&self) -> &str {
        &self.user_code
    }

    /// Whether this flow accepts a code typed on this screen.
    #[must_use]
    pub const fn accepts_manual_code(&self) -> bool {
        self.accepts_manual_code
    }
}

/// A device authorization the issuer has handed out and is waiting on.
///
/// The three things it is made of are only ever chosen together and are read
/// together at every rung of the poll ladder, so they travel as one value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedLogin {
    /// The issuer's endpoints, discovered before the code was asked for.
    metadata: Metadata,
    /// The code the person is approving, and where they approve it.
    device: DeviceAuthorization,
    /// The client the code was issued to, which may not be the one asked for.
    client_id: String,
    /// Whether a code typed on this screen may be handed to the flow.
    accepts_manual_code: bool,
}

impl PreparedLogin {
    /// The issuer's endpoints.
    #[must_use]
    pub const fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// The code the person is approving.
    #[must_use]
    pub const fn device(&self) -> &DeviceAuthorization {
        &self.device
    }

    /// The client the code was issued to.
    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// The address to put in front of the person.
    ///
    /// The one that already carries the code when the issuer offers it, because
    /// a person who follows it types nothing.
    #[must_use]
    pub fn display_url(&self) -> &str {
        self.device
            .verification_uri_complete
            .as_deref()
            .unwrap_or(&self.device.verification_uri)
    }

    /// What a person waiting on this is shown.
    #[must_use]
    pub fn snapshot(&self) -> SignInSnapshot {
        let snapshot = SignInSnapshot::polling(&self.device.verification_uri, &self.device.user_code);
        let snapshot = match self.device.verification_uri_complete.as_deref() {
            Some(uri) => snapshot.with_complete_uri(uri),
            None => snapshot,
        };
        SignInSnapshot {
            accepts_manual_code: self.accepts_manual_code,
            ..snapshot
        }
    }

    /// The same prepared sign-in, accepting a code typed on this screen.
    #[must_use]
    pub const fn with_manual_code(mut self) -> Self {
        self.accepts_manual_code = true;
        self
    }
}

#[cfg(test)]
impl PreparedLogin {
    /// A prepared sign-in for a test with no issuer to ask for one.
    pub(crate) fn for_tests(verification_uri_complete: Option<&str>) -> Self {
        Self {
            metadata: Metadata {
                issuer: "https://issuer.example".to_owned(),
                device_authorization_endpoint: "https://issuer.example/device".to_owned(),
                token_endpoint: "https://issuer.example/token".to_owned(),
                revocation_endpoint: None,
            },
            device: DeviceAuthorization {
                device_code: trogonai_harness_types::Credential::new("device-code").expect("a non-empty credential"),
                user_code: "ABCD-EFGH".to_owned(),
                verification_uri: "https://issuer.example/activate".to_owned(),
                verification_uri_complete: verification_uri_complete.map(str::to_owned),
                expires_in_seconds: 600,
                interval_seconds: 5,
            },
            client_id: DEFAULT_CLIENT_ID.to_owned(),
            accepts_manual_code: false,
        }
    }
}

/// Why a sign-in could not be started.

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    /// The end-to-end override named somewhere a sign-in must not go.
    #[error(transparent)]
    Issuer(#[from] E2eOverrideError),
    /// The issuer refused, or answered with something unusable.
    #[error(transparent)]
    OAuth(#[from] OAuthError),
}

/// Why a grant could not become a session.
#[derive(Debug, thiserror::Error)]
pub enum GrantError {
    /// The issuer handed back an access token and no way to renew it.
    ///
    /// A session that cannot be renewed would sign the person out again within
    /// the hour, so it is refused rather than stored.
    #[error("the issuer granted no way to renew the session")]
    NoRefreshToken,
    /// The grant does not say how long it lasts in any usable way.
    #[error(transparent)]
    OAuth(#[from] OAuthError),
}

/// Why a sign-in did not end in a stored session.
///
/// A future is already the answer to "has it finished yet", so what is left is the three ways
/// it can end, and two of them are a `Result`.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// Somebody stopped it, possibly after the issuer had already answered.
    #[error("the sign-in was stopped")]
    Cancelled,
    /// The wait ended without a grant.
    #[error(transparent)]
    Poll(PollError),
    /// The grant could not become a session.
    #[error(transparent)]
    Grant(#[from] GrantError),
    /// The session could not be written down.
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<PollError> for SignInError {
    fn from(error: PollError) -> Self {
        match error {
            PollError::Cancelled => Self::Cancelled,
            other => Self::Poll(other),
        }
    }
}

/// Signing a person in, over the seams doing so needs.
pub struct SignIn<'a> {
    /// Where the session ends up.
    sessions: &'a SessionStore,
    /// Where the requests go out.
    transport: &'a dyn OAuthTransport,
    /// Where the client id and the end-to-end override are read from.
    env: &'a dyn Environment,
    /// What time it is when the grant arrives.
    clock: &'a dyn Clock,
    /// Where the steps are recorded.
    tracer: Tracer,
}

impl<'a> SignIn<'a> {
    /// A sign-in over these seams, recording nothing.
    #[must_use]
    pub fn new(
        sessions: &'a SessionStore,
        transport: &'a dyn OAuthTransport,
        env: &'a dyn Environment,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            sessions,
            transport,
            env,
            clock,
            tracer: Tracer::disabled(),
        }
    }

    /// The same sign-in, recording its steps.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Asks the issuer for a code, and hands back what to show the person.
    ///
    /// A client id the issuer does not know falls back to the built-in one,
    /// which is what lets a stale override still sign somebody in rather than
    /// stopping them with a configuration error they did not set.
    ///
    /// # Errors
    ///
    /// [`PrepareError`] when the end-to-end override names somewhere off the
    /// machine, or when the issuer refuses.
    pub async fn prepare(&self) -> Result<PreparedLogin, PrepareError> {
        let issuer_url = configured_issuer_url(self.env)?;
        let metadata = discover(self.transport, &issuer_url).await?;
        validate_e2e_endpoint(&issuer_url, &metadata.device_authorization_endpoint)?;
        validate_e2e_endpoint(&issuer_url, &metadata.token_endpoint)?;

        let configured = configured_client_id(self.env);
        let device = match request_device_authorization(self.transport, &metadata, &configured).await {
            Ok(device) => {
                return Ok(PreparedLogin {
                    metadata,
                    device,
                    client_id: configured,
                    accepts_manual_code: false,
                });
            }
            Err(OAuthError::InvalidClient) if configured != DEFAULT_CLIENT_ID => {
                trace_log!(
                    self.tracer,
                    "auth",
                    "the configured client is unknown to the issuer, falling back"
                );
                request_device_authorization(self.transport, &metadata, DEFAULT_CLIENT_ID).await?
            }
            Err(refusal) => return Err(refusal.into()),
        };
        Ok(PreparedLogin {
            metadata,
            device,
            client_id: DEFAULT_CLIENT_ID.to_owned(),
            accepts_manual_code: false,
        })
    }

    /// Turns a grant into the session it stands for.
    ///
    /// # Errors
    ///
    /// [`GrantError`] when the grant cannot be renewed, or does not say how
    /// long it lasts.
    pub fn grant_session(
        &self,
        prepared: &PreparedLogin,
        token: TokenSet,
        team: Option<&Team>,
    ) -> Result<Session, GrantError> {
        let refresh_token = token.refresh_token.ok_or(GrantError::NoRefreshToken)?;
        let expires_at = expiry_timestamp(self.now(), token.expires_in_seconds)?;
        if let Some(missing) = missing_granted_scope(DEFAULT_SCOPE, &token.scope) {
            trace_log!(
                self.tracer,
                "auth",
                "the issuer reduced the grant missing_scope={missing} granted={}",
                token.scope
            );
        }
        Ok(Session {
            issuer: prepared.metadata.issuer.clone(),
            client_id: prepared.client_id.clone(),
            access_token: token.access_token,
            refresh_token,
            expires_at,
            scope: token.scope,
            token_type: token.token_type,
            team_slug: team.map(|team| team.slug().to_owned()),
            team_id: team.map(|team| team.id().to_owned()),
        })
    }

    /// Turns a grant into a signed-in session, beside the teams it reaches.
    ///
    /// The teams are read for the picker to offer, so an account whose list
    /// cannot be read is signed in with no teams to choose from rather than not
    /// signed in at all. The session it comes back with names no team: which
    /// one is a separate question, asked afterwards through
    /// [`TeamSelection::select`].
    ///
    /// # Errors
    ///
    /// [`GrantError`] when the grant cannot become a session.
    pub async fn complete(&self, prepared: &PreparedLogin, token: TokenSet) -> Result<TeamSelection, GrantError> {
        let session = self.grant_session(prepared, token, None)?;
        let teams = fetch_teams(self.transport, &session.access_token, &prepared.metadata.issuer)
            .await
            .unwrap_or_default();
        Ok(TeamSelection::new(session, teams))
    }

    /// Waits out a prepared sign-in and stores the session it comes back with.
    ///
    /// An async fn is both of those already: the caller decides what else runs while it waits,
    /// and dropping it is how the loop stops.
    ///
    /// A grant that arrives after somebody said stop is discarded rather than
    /// stored, which is why the question is asked again after the issuer answers
    /// and again after the session is built. Signing somebody in who has just
    /// asked not to be is worse than making them ask twice.
    ///
    /// # Errors
    ///
    /// [`SignInError`] when the wait ends without a grant, when the grant
    /// cannot become a session, when the session cannot be written, or when
    /// somebody stopped it.
    pub async fn run(
        &self,
        prepared: &PreparedLogin,
        prompt: &mut BrowserPrompt,
        seams: &PollSeams<'_>,
    ) -> Result<TeamSelection, SignInError> {
        let selection = self.wait(prepared, prompt, seams).await?;
        self.save(selection.session(), seams.cancel).await?;
        Ok(selection)
    }

    /// Waits out a prepared sign-in without storing the session.
    ///
    /// The command-line flow uses this form because it chooses a team before
    /// writing the new session, while the interactive sign-in runtime stores
    /// the teamless session as soon as the grant arrives.
    ///
    /// # Errors
    ///
    /// [`SignInError`] when the wait ends without a grant, when the grant
    /// cannot become a session, or when somebody stopped it.
    pub async fn wait(
        &self,
        prepared: &PreparedLogin,
        prompt: &mut BrowserPrompt,
        seams: &PollSeams<'_>,
    ) -> Result<TeamSelection, SignInError> {
        let poll = DevicePoll::of(
            self.transport,
            &prepared.metadata,
            &prepared.client_id,
            &prepared.device,
        );
        let token = poll_for_token(&poll, prompt, seams).await?;
        if seams.cancel.is_cancelled() {
            trace_log!(self.tracer, "auth", "sign-in discarded a grant after cancel");
            drop(token);
            return Err(SignInError::Cancelled);
        }

        let selection = self.complete(prepared, token).await?;
        if seams.cancel.is_cancelled() {
            trace_log!(self.tracer, "auth", "sign-in discarded a session after cancel");
            return Err(SignInError::Cancelled);
        }
        Ok(selection)
    }

    /// What time it is, on a machine whose own clock is not before the epoch.
    fn now(&self) -> UnixMillis {
        UnixMillis::from_system_time(self.clock.now()).unwrap_or_else(|| UnixMillis::new(0))
    }

    /// Writes a freshly signed-in session down as the one this machine holds.
    ///
    /// # Errors
    ///
    /// Whatever the store says when the session cannot be written.
    pub async fn save(&self, session: &Session, cancel: &CancelToken) -> Result<(), crate::session_store::StoreError> {
        self.sessions.save_new(session, cancel).await
    }
}

#[cfg(test)]
mod tests;
