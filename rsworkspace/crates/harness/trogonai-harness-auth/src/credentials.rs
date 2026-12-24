//! Which credential answers for a request, and what that request may send.
//!
//! [`CredentialResolver`] walks the precedence order: a source the person chose
//! in the hub, then the two environment variables, then the signed-in session,
//! then the key they saved. Everything it needs to look outside itself is
//! injected, so the whole order is testable without an environment, a
//! filesystem or a network.
//!
//! [`CatalogAccess`] is the other half. A public-only decision cannot carry a
//! credential or a team, because it is a different variant rather than a flag on
//! the same struct, and the only way to reach the bytes of a credential is to
//! have matched on the variant that says a request is authorized to send them.

use trogonai_harness_host::{
    CancelToken, Clock, Environment, SecretError, SecretStore, SecretStorePresence, Tracer, trace_log,
};
use trogonai_harness_types::{Credential, CredentialSource, Profile, ProviderId, UnixMillis};

use crate::chatgpt_oauth::{self, SubscriptionRefresh};
use crate::configured_credentials::{ConfiguredCredentialSlot, ConfiguredProviderCredentials};
use crate::credential_failure::classify_credential_failure;
use crate::credential_preparation::{CredentialPreparationError, prepare_resolved_credential, requested_source};
use crate::failure::CredentialRefreshMode;
use crate::grok_oauth;
use crate::oauth::{self, OAuthError};
use crate::provider_catalog::ProviderEntry;
use crate::request_path::note_request_path_credential_verified;
use crate::session::{Session, is_blank, refresh_deadline, validate_e2e_endpoint};
use crate::session_store::{DeleteOutcome, SessionMutation, SessionStore};
use crate::status::AuthStatus;
use crate::subscription_session_store::SubscriptionSessionStore;
use crate::teams::{TeamSelection, TeamsError, fetch_teams};
use crate::transport::OAuthTransport;

mod constants;
use constants::TRACE_SCOPE;

use crate::credential_types::TrogonaiLoginRefresh;
pub use crate::credential_types::{
    API_KEY_VARIABLE, AuthMode, AuthModeError, CatalogAccess, CatalogAuthority, CatalogPublicOnly,
    CatalogPublicOnlyReason, CredentialError, HOST_MANAGED_AUTH_MESSAGE, LoadFailure, LoadMode,
    MISSING_CHATGPT_CREDENTIAL_MESSAGE, MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE, MISSING_CREDENTIAL_MESSAGE,
    MISSING_GROK_CREDENTIAL_MESSAGE, MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
    MISSING_INTERACTIVE_CREDENTIAL_MESSAGE, OIDC_TOKEN_VARIABLE, Resolution, STORED_KEY_BACKEND_LABEL,
    SelectedCredential, StoredKeyReadStatus, TrogonaiLoginReadStatus, UNREADABLE_STORE_MESSAGE,
    catalog_access_after_refresh_failure, catalog_access_at, catalog_access_for_credential,
    catalog_access_for_credential_and_account, missing_credential_message, source_label, source_refreshable,
};

/// The one place a credential is chosen.
///
/// Everything is a field here, which is what lets two resolutions with different environments
/// run in the same process, and what lets a test say which sources exist rather than arranging
/// for the machine to have them.
pub struct CredentialResolver<'a> {
    sessions: &'a SessionStore,
    chatgpt_sessions: SubscriptionSessionStore,
    grok_sessions: SubscriptionSessionStore,
    secrets: &'a dyn SecretStore,
    transport: &'a dyn OAuthTransport,
    env: &'a dyn Environment,
    clock: &'a dyn Clock,
    tracer: Tracer,
    configured_providers: Option<&'a dyn ConfiguredProviderCredentials>,
}

impl std::fmt::Debug for CredentialResolver<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialResolver")
            .field("sessions", &self.sessions)
            .field("secrets", &self.secrets.backend_label())
            .finish_non_exhaustive()
    }
}

impl<'a> CredentialResolver<'a> {
    /// A resolver over one host's sessions, secrets, transport, environment and
    /// clock.
    #[must_use]
    pub fn new(
        sessions: &'a SessionStore,
        secrets: &'a dyn SecretStore,
        transport: &'a dyn OAuthTransport,
        env: &'a dyn Environment,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            chatgpt_sessions: sessions.subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT"),
            grok_sessions: sessions.subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok"),
            sessions,
            secrets,
            transport,
            env,
            clock,
            tracer: Tracer::disabled(),
            configured_providers: None,
        }
    }

    /// Records every step under the `auth` scope.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Supplies configured-provider credential slots from settings.
    #[must_use]
    pub fn with_configured_providers(mut self, configured_providers: &'a dyn ConfiguredProviderCredentials) -> Self {
        self.configured_providers = Some(configured_providers);
        self
    }

    /// Walks the precedence order and answers with the first credential it
    /// finds.
    pub async fn resolve(&self, mode: LoadMode, cancel: &CancelToken) -> Resolution {
        self.resolve_preferring(mode, None, cancel).await
    }

    /// Resolves the credential for one provider route.
    ///
    /// Non-gateway routes load only that route's login source. The gateway
    /// walks precedence, and ignores a preferred subscription source: those
    /// are billing boundaries for other routes, not a gateway choice.
    pub async fn resolve_for_provider(
        &self,
        mode: LoadMode,
        provider: ProviderId,
        preferred: Option<CredentialSource>,
        cancel: &CancelToken,
    ) -> Resolution {
        if let ProviderId::Configured(_) = provider {
            return self.resolve_configured_provider(provider).await;
        }
        if provider != ProviderId::Gateway {
            let source = ProviderEntry::of(provider)
                .map(|entry| entry.login_source)
                .expect("built-in routes are cataloged");
            return match self.load_preferred_source(mode, source, cancel).await {
                Ok(credential) => Resolution {
                    credential,
                    ..Resolution::default()
                },
                Err(error) => {
                    trace_log!(
                        self.tracer,
                        TRACE_SCOPE,
                        "provider source load failed source={source} err={}",
                        error.name()
                    );
                    Resolution {
                        failure: Some(LoadFailure { source, error }),
                        ..Resolution::default()
                    }
                }
            };
        }
        let preferred = preferred.filter(|source| {
            !matches!(
                source,
                CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription
            )
        });
        self.resolve_preferring(mode, preferred, cancel).await
    }

    /// A configured provider's credential: the environment variable its
    /// definition names, else the key saved for it with `setup`.
    async fn resolve_configured_provider(&self, provider: ProviderId) -> Resolution {
        let Some(registry) = self.configured_providers else {
            return Resolution::default();
        };
        let credential = match registry.credential_slot(provider.label()) {
            Some(ConfiguredCredentialSlot::None) | None => {
                SelectedCredential::new(Credential::empty(), CredentialSource::Configured)
            }
            Some(ConfiguredCredentialSlot::Bearer { env_var } | ConfiguredCredentialSlot::ApiKeyHeader { env_var }) => {
                // The environment wins, so one shell can override a saved key.
                match self.env_credential(&env_var, CredentialSource::Configured) {
                    Some(token) => token,
                    None => match self.saved_provider_key(provider.label()).await {
                        Some(token) => token,
                        None => return Resolution::default(),
                    },
                }
            }
        };
        Resolution {
            credential: Some(credential),
            ..Resolution::default()
        }
    }

    /// Walks the precedence order, starting with the source the person chose.
    ///
    /// `preferred` is an exact authority choice, not a precedence hint: its
    /// absence or refresh failure must not silently select a different billing,
    /// account, or team boundary. Only `None` runs automatic precedence.
    pub async fn resolve_preferring(
        &self,
        mode: LoadMode,
        preferred: Option<CredentialSource>,
        cancel: &CancelToken,
    ) -> Resolution {
        if let Some(source) = preferred {
            if source == CredentialSource::StoredKey && self.secrets.is_disabled() {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "explicit source unavailable source={source} reason=disabled"
                );
                return Resolution::default();
            }

            let chosen = match self.load_preferred_source(mode, source, cancel).await {
                Ok(chosen) => chosen,
                Err(error) => {
                    trace_log!(
                        self.tracer,
                        TRACE_SCOPE,
                        "explicit source load failed source={source} err={}",
                        error.name()
                    );
                    return unavailable_explicit_resolution(source, error);
                }
            };
            if let Some(credential) = chosen {
                return Resolution {
                    credential: Some(credential),
                    ..Resolution::default()
                };
            }
            trace_log!(self.tracer, TRACE_SCOPE, "explicit source unavailable source={source}");
            return missing_explicit_resolution(source);
        }

        if let Some(credential) = self.env_credential(OIDC_TOKEN_VARIABLE, CredentialSource::VercelOidcToken) {
            return Resolution {
                credential: Some(credential),
                ..Resolution::default()
            };
        }
        if let Some(credential) = self.env_credential(API_KEY_VARIABLE, CredentialSource::AiGatewayApiKey) {
            return Resolution {
                credential: Some(credential),
                ..Resolution::default()
            };
        }

        // A login that cannot be loaded or refreshed is one silent source, not a
        // reason to abandon resolution: the sources on either side of it already
        // fall through on failure, and a rejected refresh token must not hide a
        // stored key that works.
        let mut trogonai_login_status = TrogonaiLoginReadStatus::Absent;
        let mut failure = None;
        let trogonai_login = match self.load_trogonai_login_for_precedence(mode, cancel).await {
            Ok(credential) => credential,
            Err(error) => {
                trogonai_login_status = TrogonaiLoginReadStatus::Unavailable;
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "trogonai-agent login load failed mode={mode:?} err={}; using precedence",
                    error.name()
                );
                failure = Some(LoadFailure {
                    source: CredentialSource::TrogonaiLogin,
                    error,
                });
                None
            }
        };
        if let Some(credential) = trogonai_login {
            return Resolution {
                credential: Some(credential),
                ..Resolution::default()
            };
        }

        if self.secrets.is_disabled() {
            return Resolution {
                trogonai_login_status,
                failure,
                ..Resolution::default()
            };
        }

        let mut stored_key_status = StoredKeyReadStatus::NotFound;
        let stored = match self.stored_key_credential().await {
            Ok(credential) => credential,
            Err(error) => {
                stored_key_status = StoredKeyReadStatus::Unavailable;
                let error = CredentialError::from(error);
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "stored key load failed err={} status=unavailable",
                    error.name()
                );
                failure = Some(LoadFailure {
                    source: CredentialSource::StoredKey,
                    error,
                });
                None
            }
        };
        if let Some(credential) = stored {
            return Resolution {
                credential: Some(credential),
                trogonai_login_status,
                failure,
                ..Resolution::default()
            };
        }
        Resolution {
            stored_key_status,
            trogonai_login_status,
            failure,
            ..Resolution::default()
        }
    }

    /// Loads one named source, honouring the mode.
    ///
    /// [`CredentialResolver::load_source`] always refreshes an expired session,
    /// which [`LoadMode::Stored`] forbids, so the preferred source takes the
    /// same route the precedence walk would have taken.
    ///
    /// # Errors
    ///
    /// As [`CredentialResolver::load_source`].
    async fn load_preferred_source(
        &self,
        mode: LoadMode,
        source: CredentialSource,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        match source {
            CredentialSource::TrogonaiLogin => match mode {
                LoadMode::Stored => Ok(self.stored_trogonai_login_credential().await),
                LoadMode::RefreshIfNeeded => self.load_trogonai_login_credential(cancel).await,
            },
            CredentialSource::ChatgptSubscription => match mode {
                LoadMode::Stored => Ok(self.stored_chatgpt_credential().await),
                LoadMode::RefreshIfNeeded => self.load_chatgpt_credential(cancel).await,
            },
            CredentialSource::GrokSubscription => match mode {
                LoadMode::Stored => Ok(self.stored_grok_credential().await),
                LoadMode::RefreshIfNeeded => self.load_grok_credential(cancel).await,
            },
            _ => self.load_source(source, cancel).await,
        }
    }

    /// The signed-in session under the load mode, for the precedence walk.
    async fn load_trogonai_login_for_precedence(
        &self,
        mode: LoadMode,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        match mode {
            LoadMode::Stored => Ok(self.stored_trogonai_login_credential().await),
            LoadMode::RefreshIfNeeded => self.load_trogonai_login_credential(cancel).await,
        }
    }

    /// Loads exactly one source, ignoring precedence.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when the session had to be renewed and could not be,
    /// or when the stored key could not be read.
    pub async fn load_source(
        &self,
        source: CredentialSource,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        match source {
            CredentialSource::VercelOidcToken => Ok(self.env_credential(OIDC_TOKEN_VARIABLE, source)),
            CredentialSource::AiGatewayApiKey => Ok(self.env_credential(API_KEY_VARIABLE, source)),
            CredentialSource::TrogonaiLogin => self.load_trogonai_login_credential(cancel).await,
            CredentialSource::StoredKey => Ok(self.stored_key_credential().await?),
            CredentialSource::ChatgptSubscription => self.load_chatgpt_credential(cancel).await,
            CredentialSource::GrokSubscription => self.load_grok_credential(cancel).await,
            CredentialSource::HostManaged | CredentialSource::Configured => Ok(None),
        }
    }

    /// Whether this source has something to offer, without taking it.
    ///
    /// Asked while showing a person which ways of signing in are available, so
    /// every failure is an answer of "no" rather than an error: a store that
    /// cannot be read is not an option that can be offered.
    ///
    /// # Errors
    pub async fn source_exists(&self, source: CredentialSource) -> Result<bool, CredentialError> {
        self.require_source_storage(source).await?;
        Ok(match source {
            CredentialSource::VercelOidcToken => self.env_value(OIDC_TOKEN_VARIABLE).is_some(),
            CredentialSource::AiGatewayApiKey => self.env_value(API_KEY_VARIABLE).is_some(),
            CredentialSource::TrogonaiLogin => self.sessions.read().await.is_some(),
            CredentialSource::ChatgptSubscription => self.chatgpt_sessions.read().await.is_some(),
            CredentialSource::GrokSubscription => self.grok_sessions.read().await.is_some(),
            CredentialSource::HostManaged | CredentialSource::Configured => false,
            CredentialSource::StoredKey => {
                if self.secrets.is_disabled() {
                    false
                } else {
                    match self.secrets.presence(Profile::API_KEY_FILE).await {
                        SecretStorePresence::Present => true,
                        SecretStorePresence::Missing => false,
                        SecretStorePresence::Unavailable => {
                            trace_log!(
                                self.tracer,
                                TRACE_SCOPE,
                                "source probe failed source=stored_key err=StoredKeyUnreadable"
                            );
                            return Err(CredentialError::Secrets(SecretError::Unreadable));
                        }
                    }
                }
            }
        })
    }

    /// Whether a source is present, without loading its secret bytes.
    pub async fn source_presence(&self, source: CredentialSource) -> SecretStorePresence {
        match source {
            CredentialSource::VercelOidcToken => {
                if self.env_value(OIDC_TOKEN_VARIABLE).is_some() {
                    SecretStorePresence::Present
                } else {
                    SecretStorePresence::Missing
                }
            }
            CredentialSource::AiGatewayApiKey => {
                if self.env_value(API_KEY_VARIABLE).is_some() {
                    SecretStorePresence::Present
                } else {
                    SecretStorePresence::Missing
                }
            }
            CredentialSource::TrogonaiLogin => {
                if self.sessions.read().await.is_some() {
                    SecretStorePresence::Present
                } else {
                    SecretStorePresence::Missing
                }
            }
            CredentialSource::StoredKey => {
                if self.secrets.is_disabled() {
                    SecretStorePresence::Missing
                } else {
                    self.secrets.presence(Profile::API_KEY_FILE).await
                }
            }
            CredentialSource::ChatgptSubscription => {
                if self.chatgpt_sessions.read().await.is_some() {
                    SecretStorePresence::Present
                } else {
                    SecretStorePresence::Missing
                }
            }
            CredentialSource::GrokSubscription => {
                if self.grok_sessions.read().await.is_some() {
                    SecretStorePresence::Present
                } else {
                    SecretStorePresence::Missing
                }
            }
            CredentialSource::HostManaged | CredentialSource::Configured => SecretStorePresence::Missing,
        }
    }

    /// Refuses a refreshable source whose storage cannot be asked.
    ///
    /// # Errors
    ///
    /// [`CredentialError::StorageUnavailable`] when presence is unavailable.
    pub async fn require_source_storage(&self, source: CredentialSource) -> Result<(), CredentialError> {
        if !source_refreshable(source) {
            return Ok(());
        }
        if self.source_presence(source).await == SecretStorePresence::Unavailable {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "credential storage unavailable source={source}"
            );
            return Err(CredentialError::StorageUnavailable);
        }
        Ok(())
    }

    /// The signed-in session's access token, renewing it if it has expired.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when the session has expired and renewing it failed.
    /// A person with no session is not an error.
    pub async fn load_trogonai_login_credential(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.require_source_storage(CredentialSource::TrogonaiLogin).await?;
        let Some(session) = self.sessions.read().await else {
            return Ok(None);
        };
        if session.expired(self.now()) {
            return self
                .refresh_trogonai_login_credential_locked(TrogonaiLoginRefresh::IfNeeded, cancel)
                .await;
        }
        Ok(Some(credential_from_session(session, None)))
    }

    /// Stores an API key, so that [`CredentialSource::StoredKey`] finds it.
    ///
    /// # Errors
    ///
    /// [`SecretError`] when the host has no store, has one turned off, or would
    /// not take the write.
    pub async fn store_api_key(&self, api_key: &Credential) -> Result<(), SecretError> {
        self.secrets.store(Profile::API_KEY_FILE, api_key.expose()).await
    }

    /// The signed-in session's token on its own, renewed on the caller's terms.
    ///
    /// Answers with nothing for any source other than a signed-in session,
    /// because no other source has a token that renewing could change.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when the session had to be renewed and could not be.
    pub async fn refresh_trogonai_login_token(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
        cancel: &CancelToken,
    ) -> Result<Option<Credential>, CredentialError> {
        Ok(self
            .refresh_credential_for_account(source, mode, None, cancel)
            .await?
            .map(|credential| credential.token))
    }

    /// Renews one refreshable source and checks that its account still matches.
    ///
    /// Answers with nothing for sources that do not renew, and for a source
    /// that has nothing stored. When `expected_account_id` is set, a missing or
    /// different account is a fault rather than a new credential to adopt.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when renewal fails or the account no longer matches.
    pub async fn refresh_credential_for_account(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
        expected_account_id: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        if !source_refreshable(source) {
            return Ok(None);
        }

        let Some(credential) = self.load_credential_for_refresh(source, mode, cancel).await? else {
            return Ok(None);
        };

        if let Some(expected) = expected_account_id {
            let Some(actual) = credential.account_id() else {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "credential refresh rejected stage=account_missing source={source}"
                );
                return Err(CredentialError::AccountChanged);
            };
            if actual != expected {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "credential refresh rejected stage=account_changed source={source}"
                );
                return Err(CredentialError::AccountChanged);
            }
        }

        note_request_path_credential_verified(source, self.now());
        Ok(Some(credential))
    }

    async fn load_credential_for_refresh(
        &self,
        source: CredentialSource,
        mode: CredentialRefreshMode,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        match source {
            CredentialSource::TrogonaiLogin => match mode {
                CredentialRefreshMode::IfNeeded => self.load_trogonai_login_credential(cancel).await,
                CredentialRefreshMode::Force => self.refresh_trogonai_login_credential(cancel).await,
            },
            CredentialSource::ChatgptSubscription => match mode {
                CredentialRefreshMode::IfNeeded => self.load_chatgpt_credential(cancel).await,
                CredentialRefreshMode::Force => self.refresh_chatgpt_credential(cancel).await,
            },
            CredentialSource::GrokSubscription => match mode {
                CredentialRefreshMode::IfNeeded => self.load_grok_credential(cancel).await,
                CredentialRefreshMode::Force => self.refresh_grok_credential(cancel).await,
            },
            _ => Ok(None),
        }
    }

    /// How the runtime is signed in for one provider route, without changing anything.
    ///
    /// Resolves in [`LoadMode::Stored`], because a diagnostic must not repair
    /// what it reports: renewing rewrites the session file and goes to the
    /// network, so a session past its deadline is reported as expired rather
    /// than quietly renewed by the act of asking about it.
    ///
    /// A resolution that fails is not a status that fails. What the store holds
    /// is then unknown rather than absent, which is what
    /// [`StoredKeyReadStatus::Unavailable`] says and what the sentence shown to
    /// somebody with nothing signed in is chosen from.
    ///
    /// `provider` is what makes the answer true rather than merely plausible. A report that
    /// resolves provider-blind names whichever credential ranks highest, which on a machine
    /// holding both a gateway key and a subscription is not the one a turn would use.
    pub async fn status_snapshot_for_provider(
        &self,
        provider: Option<ProviderId>,
        preferred: Option<CredentialSource>,
        cancel: &CancelToken,
    ) -> AuthStatus {
        let chatgpt_connected = self.probe_source_exists(CredentialSource::ChatgptSubscription).await;
        let grok_connected = self.probe_source_exists(CredentialSource::GrokSubscription).await;

        let resolution = match provider {
            Some(provider) => {
                self.resolve_for_provider(LoadMode::Stored, provider, preferred, cancel)
                    .await
            }
            None => self.resolve_preferring(LoadMode::Stored, preferred, cancel).await,
        };

        let resolved_source = resolution.credential.as_ref().map(|credential| credential.source);
        let mut gateway_connected = resolved_source.is_some()
            && !matches!(
                resolved_source,
                Some(
                    CredentialSource::ChatgptSubscription
                        | CredentialSource::GrokSubscription
                        | CredentialSource::Configured
                )
            );
        let gateway_probe_required = matches!(
            provider,
            Some(ProviderId::Codex | ProviderId::Grok | ProviderId::Configured(_))
        ) || matches!(
            resolved_source,
            Some(CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription)
        );
        if gateway_probe_required {
            for source in [
                CredentialSource::VercelOidcToken,
                CredentialSource::AiGatewayApiKey,
                CredentialSource::TrogonaiLogin,
                CredentialSource::StoredKey,
            ] {
                if self.probe_source_exists(source).await {
                    gateway_connected = true;
                    break;
                }
            }
        }

        let connection_flags = (gateway_connected, chatgpt_connected, grok_connected);

        if let Some(credential) = resolution.credential {
            let mut status = AuthStatus::from_source(credential.source)
                .with_stored_key_status(resolution.stored_key_status)
                .with_trogonai_login_status(resolution.trogonai_login_status)
                .with_connection_flags(connection_flags.0, connection_flags.1, connection_flags.2);
            if credential.needs_refresh_at(self.now()) {
                status = status.expired();
            }
            if let Some(team) = credential.display_team() {
                status = status.with_team(team);
            }
            status
        } else {
            let required_source = provider
                .map(|provider| requested_source(provider, preferred))
                .unwrap_or(preferred);
            let failure = resolution
                .failure
                .as_ref()
                .map(|failure| classify_credential_failure(failure.source, &failure.error));
            AuthStatus::new()
                .with_required_source(required_source)
                .with_stored_key_status(resolution.stored_key_status)
                .with_trogonai_login_status(resolution.trogonai_login_status)
                .with_failure(failure)
                .with_connection_flags(connection_flags.0, connection_flags.1, connection_flags.2)
        }
    }

    async fn probe_source_exists(&self, source: CredentialSource) -> bool {
        self.source_exists(source).await.unwrap_or(false)
    }

    /// The signed-in session and the teams the account behind it reaches.
    ///
    /// The session lock is released before the teams are asked for. Holding it
    /// across a request to somebody else's server would leave every other
    /// process on the machine waiting on a network round trip, and there is
    /// nothing to protect: the list is read, not written.
    ///
    /// # Errors
    ///
    /// [`TeamsError`] when nobody is signed in, when the session had expired
    /// and renewing it did not work, or when the list could not be read.
    pub async fn team_selection(&self, cancel: &CancelToken) -> Result<TeamSelection, TeamsError> {
        let session = {
            let mutation = self
                .sessions
                .begin_existing(cancel)
                .await?
                .ok_or(TeamsError::NoSession)?;
            let mut session = mutation.load().await?.ok_or(TeamsError::NoSession)?;
            if session.expired(self.now()) {
                self.refresh_trogonai_session(&mutation, &mut session).await?;
            }
            session
        };
        let teams = fetch_teams(self.transport, &session.access_token, &session.issuer).await?;
        Ok(TeamSelection::new(session, teams))
    }

    /// Where every step of a resolution is recorded.
    #[must_use]
    pub const fn tracer(&self) -> &Tracer {
        &self.tracer
    }

    /// The signed-in session's access token exactly as stored.
    ///
    /// Reads and refreshes nothing, which is what a diagnostic needs: reporting
    /// on a session must not rewrite it.
    pub async fn stored_trogonai_login_credential(&self) -> Option<SelectedCredential> {
        if self
            .require_source_storage(CredentialSource::TrogonaiLogin)
            .await
            .is_err()
        {
            return None;
        }
        let session = self.sessions.read().await?;
        Some(credential_from_session(session, None))
    }

    /// Renews the signed-in session whether or not it has expired.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when the issuer refuses, the lock is held, or the new
    /// session cannot be written.
    pub async fn refresh_trogonai_login_credential(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.refresh_trogonai_login_credential_locked(TrogonaiLoginRefresh::Force, cancel)
            .await
    }

    /// Renews the session under the lock that says who may change it.
    ///
    /// The session is read again inside the lock, because another runtime may have
    /// refreshed it while this one was waiting, in which case there is nothing
    /// left to do and the refresh token that was about to be spent is already
    /// spent.
    async fn refresh_trogonai_login_credential_locked(
        &self,
        mode: TrogonaiLoginRefresh,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.require_source_storage(CredentialSource::TrogonaiLogin).await?;
        let Some(mutation) = self.sessions.begin_existing(cancel).await? else {
            return Ok(None);
        };
        let Some(mut session) = mutation.load().await? else {
            return Ok(None);
        };

        let mut refreshed_at = None;
        if mode == TrogonaiLoginRefresh::Force || session.expired(self.now()) {
            self.refresh_trogonai_session(&mutation, &mut session).await?;
            refreshed_at = Some(self.now());
        }
        Ok(Some(credential_from_session(session, refreshed_at)))
    }

    /// Trades the session's refresh token for a new grant and stores it.
    ///
    /// A refresh the issuer rejects as terminal retires the session rather than
    /// leaving a grant that can never succeed again. A renewal that cannot be
    /// written back retires as well: the refresh token was already spent.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when discovery, the refresh request, the endpoint
    /// check, retirement or the write fails.
    pub async fn refresh_trogonai_session(
        &self,
        mutation: &SessionMutation<'_>,
        session: &mut Session,
    ) -> Result<(), CredentialError> {
        let issuer = session.issuer.clone();
        let metadata = match oauth::discover(self.transport, &issuer).await {
            Ok(metadata) => metadata,
            Err(error) => return Err(error.into()),
        };
        validate_e2e_endpoint(&issuer, &metadata.token_endpoint)?;

        let refreshed =
            match oauth::refresh_token(self.transport, &metadata, &session.client_id, &session.refresh_token).await {
                Ok(refreshed) => refreshed,
                Err(OAuthError::InvalidResponse) => {
                    trace_log!(
                        self.tracer,
                        TRACE_SCOPE,
                        "retiring trogonai-agent login session reason=InvalidOAuthResponse"
                    );
                    self.retire_trogonai_session(mutation).await?;
                    return Err(CredentialError::NoRefreshToken);
                }
                Err(error) => {
                    if refresh_rejection_requires_sign_in(&error) {
                        trace_log!(
                            self.tracer,
                            TRACE_SCOPE,
                            "retiring terminal trogonai-agent login session reason={}",
                            CredentialError::OAuth(error.clone()).name()
                        );
                        self.retire_trogonai_session(mutation).await?;
                    }
                    return Err(error.into());
                }
            };

        let Some(rotated_refresh_token) = refreshed.refresh_token else {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "retiring trogonai-agent login session reason=NoRefreshToken"
            );
            self.retire_trogonai_session(mutation).await?;
            return Err(CredentialError::NoRefreshToken);
        };
        let expires_at = match oauth::expiry_timestamp(self.now(), refreshed.expires_in_seconds) {
            Ok(expires_at) => expires_at,
            Err(error) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "retiring trogonai-agent login session reason={}",
                    CredentialError::OAuth(error.clone()).name()
                );
                self.retire_trogonai_session(mutation).await?;
                return Err(CredentialError::NoRefreshToken);
            }
        };

        session.access_token = refreshed.access_token;
        session.refresh_token = rotated_refresh_token;
        session.scope = refreshed.scope;
        session.token_type = refreshed.token_type;
        session.expires_at = expires_at;

        if let Err(error) = mutation.save(session).await {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "retiring trogonai-agent login session after refresh save failed err={}",
                error.name()
            );
            if let Err(cleanup) = self.retire_trogonai_session(mutation).await {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "trogonai-agent login session retirement failed err={}",
                    cleanup.name()
                );
            }
            return Err(CredentialError::SessionCleanupUncertain);
        }
        Ok(())
    }

    /// Deletes a session that can no longer be renewed.
    async fn retire_trogonai_session(&self, mutation: &SessionMutation<'_>) -> Result<(), CredentialError> {
        match mutation.delete().await {
            Ok(DeleteOutcome::Deleted) | Ok(DeleteOutcome::Missing) => Ok(()),
            Ok(DeleteOutcome::DeletedNotDurable) | Err(_) => Err(CredentialError::SessionCleanupUncertain),
        }
    }

    /// A credential from an environment variable, when it holds one.
    fn env_credential(&self, name: &str, source: CredentialSource) -> Option<SelectedCredential> {
        let value = self.env_value(name)?;
        Credential::new(&value)
            .ok()
            .map(|token| SelectedCredential::new(token, source))
    }

    /// A variable's value, with the whitespace around it removed.
    fn env_value(&self, name: &str) -> Option<String> {
        let raw = self.env.var(name)?;
        let trimmed = raw.trim_matches(is_blank);
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }

    /// The Codex subscription's access token, renewing it if it has expired.
    pub async fn load_chatgpt_credential(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.require_source_storage(CredentialSource::ChatgptSubscription)
            .await?;
        let access = chatgpt_oauth::load_chatgpt_access(
            &self.chatgpt_sessions,
            self.transport,
            self.env,
            self.clock,
            SubscriptionRefresh::IfNeeded,
            cancel,
            &self.tracer,
        )
        .await?;
        Ok(access.map(subscription_credential_from_access(
            CredentialSource::ChatgptSubscription,
        )))
    }

    /// The Grok subscription's access token, renewing it if it has expired.
    pub async fn load_grok_credential(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.require_source_storage(CredentialSource::GrokSubscription).await?;
        let access = grok_oauth::load_grok_access(
            &self.grok_sessions,
            self.transport,
            self.env,
            self.clock,
            SubscriptionRefresh::IfNeeded,
            cancel,
            &self.tracer,
        )
        .await?;
        Ok(access.map(subscription_credential_from_access(CredentialSource::GrokSubscription)))
    }

    /// Renews the Codex subscription whether or not it has expired.
    pub async fn refresh_chatgpt_credential(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.require_source_storage(CredentialSource::ChatgptSubscription)
            .await?;
        let access = chatgpt_oauth::load_chatgpt_access(
            &self.chatgpt_sessions,
            self.transport,
            self.env,
            self.clock,
            SubscriptionRefresh::Force,
            cancel,
            &self.tracer,
        )
        .await?;
        Ok(access.map(subscription_credential_from_access(
            CredentialSource::ChatgptSubscription,
        )))
    }

    /// Renews the Grok subscription whether or not it has expired.
    pub async fn refresh_grok_credential(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        self.require_source_storage(CredentialSource::GrokSubscription).await?;
        let access = grok_oauth::load_grok_access(
            &self.grok_sessions,
            self.transport,
            self.env,
            self.clock,
            SubscriptionRefresh::Force,
            cancel,
            &self.tracer,
        )
        .await?;
        Ok(access.map(subscription_credential_from_access(CredentialSource::GrokSubscription)))
    }

    /// The Codex subscription exactly as stored, without renewing it.
    pub async fn stored_chatgpt_credential(&self) -> Option<SelectedCredential> {
        if self
            .require_source_storage(CredentialSource::ChatgptSubscription)
            .await
            .is_err()
        {
            return None;
        }
        let access = chatgpt_oauth::load_chatgpt_access(
            &self.chatgpt_sessions,
            self.transport,
            self.env,
            self.clock,
            SubscriptionRefresh::Stored,
            &CancelToken::new(),
            &self.tracer,
        )
        .await
        .ok()??;
        Some(subscription_credential_from_access(
            CredentialSource::ChatgptSubscription,
        )(access))
    }

    /// The Grok subscription exactly as stored, without renewing it.
    pub async fn stored_grok_credential(&self) -> Option<SelectedCredential> {
        if self
            .require_source_storage(CredentialSource::GrokSubscription)
            .await
            .is_err()
        {
            return None;
        }
        let access = grok_oauth::load_grok_access(
            &self.grok_sessions,
            self.transport,
            self.env,
            self.clock,
            SubscriptionRefresh::Stored,
            &CancelToken::new(),
            &self.tracer,
        )
        .await
        .ok()??;
        Some(subscription_credential_from_access(CredentialSource::GrokSubscription)(
            access,
        ))
    }

    /// The key saved for one configured provider, when the store has one and
    /// is turned on. A store that cannot be read is treated as holding none:
    /// the provider then reports its credential as missing.
    async fn saved_provider_key(&self, provider: &str) -> Option<SelectedCredential> {
        if self.secrets.is_disabled() {
            return None;
        }
        let stored = self
            .secrets
            .load(&Profile::provider_api_key_file(provider))
            .await
            .ok()??;
        Credential::new(&stored)
            .ok()
            .map(|token| SelectedCredential::new(token, CredentialSource::Configured))
    }

    /// The key the person saved, when the store has one and is turned on.
    async fn stored_key_credential(&self) -> Result<Option<SelectedCredential>, SecretError> {
        if self.secrets.is_disabled() {
            return Ok(None);
        }
        let Some(stored) = self.secrets.load(Profile::API_KEY_FILE).await? else {
            return Ok(None);
        };
        Ok(Credential::new(&stored)
            .ok()
            .map(|token| SelectedCredential::new(token, CredentialSource::StoredKey)))
    }

    /// The host's idea of now.
    fn now(&self) -> UnixMillis {
        oauth::now_on(self.clock)
    }
}

/// An explicit preferred source that was absent.
fn missing_explicit_resolution(source: CredentialSource) -> Resolution {
    match source {
        CredentialSource::TrogonaiLogin => Resolution {
            trogonai_login_status: TrogonaiLoginReadStatus::Absent,
            ..Resolution::default()
        },
        CredentialSource::StoredKey => Resolution {
            stored_key_status: StoredKeyReadStatus::NotFound,
            ..Resolution::default()
        },
        _ => Resolution::default(),
    }
}

/// An explicit preferred source that failed while loading.
fn unavailable_explicit_resolution(source: CredentialSource, error: CredentialError) -> Resolution {
    let mut resolution = match source {
        CredentialSource::TrogonaiLogin => Resolution {
            trogonai_login_status: TrogonaiLoginReadStatus::Unavailable,
            ..Resolution::default()
        },
        CredentialSource::StoredKey => Resolution {
            stored_key_status: StoredKeyReadStatus::Unavailable,
            ..Resolution::default()
        },
        _ => Resolution::default(),
    };
    resolution.failure = Some(LoadFailure { source, error });
    resolution
}

/// Whether a refresh rejection means the stored grant can never succeed again.
fn refresh_rejection_requires_sign_in(error: &OAuthError) -> bool {
    matches!(
        error,
        OAuthError::InvalidGrant | OAuthError::AccessDenied | OAuthError::ExpiredToken | OAuthError::InvalidClient
    )
}

/// Takes the session's access token and the team it named.
fn credential_from_session(session: Session, refreshed_at: Option<UnixMillis>) -> SelectedCredential {
    SelectedCredential {
        token: session.access_token,
        source: CredentialSource::TrogonaiLogin,
        account_id: None,
        team_id: session.team_id,
        team_slug: session.team_slug,
        refresh_after: Some(credential_refresh_after(session.expires_at, refreshed_at)),
    }
}

/// When a credential taken from a session has to be refreshed.
///
/// Normally that is the session's refresh deadline, a minute before it expires.
/// A grant that was just refreshed and is shorter than that minute would be due
/// for refreshing the moment it arrived, so a credential refreshed at a moment
/// after its own deadline is good until it actually expires. Otherwise a token
/// with fifty seconds left sends its holder straight back into a refresh it just
/// completed.
fn subscription_credential_from_access(
    source: CredentialSource,
) -> impl FnOnce(chatgpt_oauth::LoadedSubscriptionAccess) -> SelectedCredential {
    move |access| SelectedCredential {
        token: access.access_token,
        source,
        account_id: Some(access.account_id),
        team_id: None,
        team_slug: None,
        refresh_after: Some(access.refresh_after),
    }
}

fn credential_refresh_after(expires_at: UnixMillis, refreshed_at: Option<UnixMillis>) -> UnixMillis {
    let deadline = refresh_deadline(expires_at);
    match refreshed_at {
        None => deadline,
        Some(refreshed) if deadline > refreshed => deadline,
        Some(_) => expires_at,
    }
}

impl CredentialResolver<'_> {
    /// Resolves and refreshes one provider credential.
    ///
    /// Nothing means authentication is needed. Storage, transport and authority
    /// failures stay errors. A non-null `preferred` on the gateway route is an
    /// exact source choice, not a precedence hint.
    pub async fn prepare_credential(
        &self,
        provider: ProviderId,
        preferred: Option<CredentialSource>,
        now: UnixMillis,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialPreparationError> {
        let mut resolution = self
            .resolve_for_provider(LoadMode::RefreshIfNeeded, provider, preferred, cancel)
            .await;
        prepare_resolved_credential(provider, now, &mut resolution)
    }
}

#[cfg(test)]
mod tests;
