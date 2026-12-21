//! Application-level authentication coordination.

use async_trait::async_trait;
use trogonai_harness_auth::{
    AuthRuntime, CredentialDirectory, FailureSnapshot, LogoutResult, PickerRuntime, PrepareError, ProviderSwitchIntent,
    REMOTE_REVOCATION_WARNING, SaveResult, SessionNotDeletedError, SessionStore, SignIn, TeamChangeError, logout,
};
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_host::{CancelToken, Capability, RuntimeProfile, UrlOpener};
use trogonai_harness_types::{CredentialSource, NoticeTone, SemanticNotice, UnixMillis};

pub use crate::constants::PROVIDER_BUSY_MESSAGE;
use crate::constants::TOPIC;

/// Picks the model id to activate from a fetched catalog and two preferences.
#[must_use]
pub fn select_catalog_model<'a>(
    entries: &'a [CatalogEntry],
    primary: Option<&'a str>,
    secondary: Option<&'a str>,
) -> Option<&'a str> {
    for candidate in [primary, secondary].into_iter().flatten() {
        if entries.iter().any(|entry| entry.id.as_str() == candidate) {
            return Some(candidate);
        }
    }
    entries.first().map(|entry| entry.id.as_str())
}

/// Chooses the provider-switch failure text for manual and post-OAuth paths.
#[must_use]
pub fn provider_failure_message<'a>(intent: ProviderSwitchIntent, ordinary: &'a str, after_oauth: &'a str) -> &'a str {
    if intent == ProviderSwitchIntent::PostOauth {
        after_oauth
    } else {
        ordinary
    }
}

/// Which part of the interactive surface must be redrawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRender {
    /// The credential picker and status live in the footer.
    Footer,
    /// A blocking boundary needs the notice's first frame immediately.
    FirstFrame,
}

/// What routing one byte through the authentication picker produced.
#[derive(Debug)]
pub struct PickerByte {
    /// Whether the authentication picker owned the byte.
    pub consumed: bool,
    /// The key handed off for asynchronous validation and storage.
    pub submitted_api_key: Option<trogonai_harness_auth::SecretBytes>,
}

/// The lower-level services picker choices may need.
pub struct Services<'a> {
    /// Where credentials are probed and loaded.
    pub directory: &'a dyn CredentialDirectory,
    /// Cancellation shared by the current app operation.
    pub cancel: &'a CancelToken,
    /// The durable login session store.
    pub sessions: &'a SessionStore,
    /// The OAuth issuer transport.
    pub transport: &'a dyn trogonai_harness_auth::OAuthTransport,
    /// The prepared login flow.
    pub sign_in: &'a SignIn<'a>,
    /// The host browser launcher.
    pub opener: &'a dyn UrlOpener,
    /// The current host time.
    pub now: UnixMillis,
    /// Whether beginning sign-in should launch a browser automatically.
    pub open_browser: bool,
}

/// App-owned effects authentication coordination leaves behind.
#[async_trait(?Send)]
pub trait Effects {
    /// A failure writing or flushing app state.
    type Error;

    /// Adds one semantic notice to the transcript.
    async fn write_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Requests one surface to be redrawn.
    fn request_render(&mut self, render: AuthRender);

    /// Flushes visible state before work that may block outside the app.
    async fn flush_before_external_work(&mut self) -> Result<(), Self::Error>;

    /// Remembers an explicit source choice.
    async fn remember_source(&mut self, source: CredentialSource);

    /// Clears an explicit source choice so precedence decides again.
    async fn forget_source(&mut self);

    /// Invalidates every app-owned value derived from the active credential.
    fn credential_changed(&mut self, auth: &AuthRuntime, now: UnixMillis);
}

/// Why app-level authentication coordination could not finish.
#[derive(Debug, thiserror::Error)]
pub enum Error<E> {
    /// The app could not write or flush its own state.
    #[error("the app could not record the authentication change")]
    Effects(E),
    /// A named credential source could not be read.
    #[error(transparent)]
    Selection(#[from] trogonai_harness_auth::SelectionError),
    /// The login session could not be removed.
    #[error(transparent)]
    Logout(#[from] SessionNotDeletedError),
}

/// The application-level authentication runtime for one host profile.
#[derive(Debug, Clone, Copy)]
pub struct Runtime {
    profile: RuntimeProfile,
}

impl Runtime {
    /// Coordinates authentication for this host profile.
    #[must_use]
    pub const fn new(profile: RuntimeProfile) -> Self {
        Self { profile }
    }

    /// Whether this profile owns OAuth authentication or delegates it to JS.
    #[must_use]
    pub const fn oauth_auth_enabled(self) -> bool {
        self.profile.allows(Capability::NativeAuth) || self.profile.allows(Capability::JsHostAuth)
    }

    /// Makes sure an interactive prompt has some credential source selected.
    pub async fn ensure_prompt_credential<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &(impl CredentialDirectory + ?Sized),
        effects: &mut E,
    ) -> Result<bool, Error<E::Error>> {
        if auth.credential_source().is_some() {
            return Ok(true);
        }
        if auth.view().onboarding_skipped {
            effects
                .write_notice(notice(
                    NoticeTone::Error,
                    trogonai_harness_auth::MISSING_INTERACTIVE_CREDENTIAL_MESSAGE,
                ))
                .await
                .map_err(Error::Effects)?;
        } else if !picker.view(auth).active {
            auth.refresh_source_inventory(directory).await;
            picker.open_onboarding(auth);
        }
        effects.request_render(AuthRender::Footer);
        Ok(false)
    }

    /// Opens the root credential setup screen where the profile permits it.
    pub async fn open_setup_hub<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &(impl CredentialDirectory + ?Sized),
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        if !self.profile.allows(Capability::NativeAuth) {
            return self
                .say(
                    effects,
                    NoticeTone::Warning,
                    "API key setup is unavailable in this WASM session.",
                )
                .await;
        }
        auth.refresh_source_inventory(directory).await;
        picker.open(auth);
        effects.request_render(AuthRender::Footer);
        Ok(())
    }

    /// Opens the sign-in URL while leaving the picker available as fallback.
    pub async fn open_sign_in_browser(self, picker: &PickerRuntime, opener: &dyn UrlOpener) -> bool {
        let Some(url) = picker.sign_in_browser_url() else {
            return false;
        };
        opener.open(url).await
    }

    /// Routes one raw input byte through sign-in, team search, or API-key entry.
    ///
    /// The submitted API key is returned to the caller instead of starting a
    /// worker thread. The caller may spawn or await [`trogonai_harness_auth::save_api_key`]
    /// without tying this core crate to a runtime.
    pub async fn route_picker_byte<E: Effects>(
        self,
        auth: &AuthRuntime,
        picker: &mut PickerRuntime,
        byte: u8,
        opener: &dyn UrlOpener,
        effects: &mut E,
    ) -> PickerByte {
        if picker.sign_in_entry_active() {
            match byte {
                3 | 4 => {
                    picker.back();
                }
                b'\r' | b'\n' => {
                    let _ = self.open_sign_in_browser(picker, opener).await;
                }
                _ => {}
            }
            effects.request_render(AuthRender::Footer);
            return PickerByte {
                consumed: true,
                submitted_api_key: None,
            };
        }
        if picker.team_picker_active() {
            let consumed = match byte {
                8 | 127 => picker.delete_team_query(auth),
                _ => picker.type_team_query(auth, byte),
            };
            if consumed {
                effects.request_render(AuthRender::Footer);
                return PickerByte {
                    consumed: true,
                    submitted_api_key: None,
                };
            }
        }
        if !picker.api_key_entry_active() {
            return PickerByte {
                consumed: false,
                submitted_api_key: None,
            };
        }
        let submitted_api_key = match byte {
            3 | 4 => {
                picker.back();
                None
            }
            b'\r' | b'\n' => picker.take_api_key(),
            8 | 127 => {
                picker.delete_api_key();
                None
            }
            _ => {
                picker.type_api_key(byte);
                None
            }
        };
        effects.request_render(AuthRender::Footer);
        PickerByte {
            consumed: true,
            submitted_api_key,
        }
    }

    /// Whether a decoded escape action belongs to an active auth entry stage.
    #[must_use]
    pub fn route_picker_escape_action(self, picker: &PickerRuntime, is_escape_or_remapped_byte: bool) -> bool {
        (picker.sign_in_entry_active() || picker.api_key_entry_active()) && !is_escape_or_remapped_byte
    }

    /// Selects one credential source and invalidates state only when it changed.
    pub async fn select_credential_source<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        source: CredentialSource,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<bool, Error<E::Error>> {
        let Some(changed) = auth.select_source(source, directory, cancel).await? else {
            return Ok(false);
        };
        self.apply_credential_change(auth, changed, now, effects);
        Ok(true)
    }

    /// Applies a source chosen from the picker.
    pub async fn apply_source_choice<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        source: CredentialSource,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        if !self
            .select_credential_source(auth, source, directory, cancel, now, effects)
            .await?
        {
            return self
                .say(
                    effects,
                    NoticeTone::Warning,
                    "That credential is no longer available. The current source is unchanged.",
                )
                .await;
        }
        effects.remember_source(source).await;
        self.say(
            effects,
            NoticeTone::Neutral,
            format!(
                "Switched credential to {}.",
                trogonai_harness_auth::source_label(source)
            ),
        )
        .await
    }

    /// Applies a team chosen from the picker.
    #[allow(
        clippy::too_many_arguments,
        reason = "team selection crosses picker, session-store, credential, and app boundaries"
    )]
    pub async fn apply_team_choice<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        sessions: &SessionStore,
        index: usize,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        let Some(selection) = picker.team_selection().cloned() else {
            return Ok(());
        };
        let Some(team) = selection.teams().get(index) else {
            return Ok(());
        };
        let body = format!("Changed Vercel team to {} ({}).", team.name(), team.slug());
        let selected = match selection.select(sessions, index, cancel).await {
            Ok(selected) => selected,
            Err(error) => {
                picker.close();
                return self.write_team_error(effects, &error).await;
            }
        };

        if auth.credential_source() == Some(CredentialSource::TrogonaiLogin) {
            let changed = auth.adopt_team(&selected);
            self.apply_credential_change(auth, changed, now, effects);
        } else if !self
            .select_credential_source(auth, CredentialSource::TrogonaiLogin, directory, cancel, now, effects)
            .await?
        {
            picker.close();
            return self
                .say(
                    effects,
                    NoticeTone::Error,
                    "Changed the Vercel team, but the trogonai-agent login credential could not be loaded.",
                )
                .await;
        }
        effects.remember_source(CredentialSource::TrogonaiLogin).await;
        picker.close();
        self.say(effects, NoticeTone::Neutral, body).await
    }

    /// Applies the result of a completed API-key save.
    pub async fn apply_api_key_save_result<E: Effects>(
        self,
        auth: &AuthRuntime,
        result: SaveResult,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        let (tone, body) = match result {
            SaveResult::Empty => return Ok(()),
            SaveResult::Saved { adopted } => {
                if adopted {
                    effects.credential_changed(auth, now);
                }
                effects.remember_source(CredentialSource::StoredKey).await;
                (
                    NoticeTone::Neutral,
                    format!(
                        "Saved the API key to {} and made it active.",
                        trogonai_harness_auth::STORED_KEY_BACKEND_LABEL
                    ),
                )
            }
            SaveResult::GatewayRefused => (
                NoticeTone::Error,
                "The AI Gateway refused that API key. Nothing was stored.".to_owned(),
            ),
            SaveResult::GatewayUnavailable => (
                NoticeTone::Error,
                "Could not verify that API key with AI Gateway. Nothing was stored.".to_owned(),
            ),
            SaveResult::StoreFailed => (
                NoticeTone::Error,
                format!(
                    "Could not save the API key to {}. Nothing was stored.",
                    trogonai_harness_auth::STORED_KEY_BACKEND_LABEL
                ),
            ),
            SaveResult::ReloadFailed => (
                NoticeTone::Warning,
                format!(
                    "Saved the API key to {}, but could not make it active.",
                    trogonai_harness_auth::STORED_KEY_BACKEND_LABEL
                ),
            ),
        };
        self.say(effects, tone, body).await
    }

    /// Signs out and reconciles the live credential afterwards.
    #[allow(
        clippy::too_many_arguments,
        reason = "logout crosses session-store, transport, credential, and app boundaries"
    )]
    pub async fn run_logout<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        sessions: &SessionStore,
        transport: &dyn trogonai_harness_auth::OAuthTransport,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        if !self.oauth_auth_enabled() {
            return self
                .say(
                    effects,
                    NoticeTone::Warning,
                    "Authentication is owned by the embedding SDK for this WASM session.",
                )
                .await;
        }
        effects.flush_before_external_work().await.map_err(Error::Effects)?;
        let result = match logout(sessions, transport, cancel).await {
            Ok(result) => result,
            Err(_) => {
                return self
                    .write_auth_notice(
                        effects,
                        NoticeTone::Error,
                        "Could not complete trogonai-agent logout. The current source is unchanged.",
                    )
                    .await;
            }
        };
        self.apply_logout_result(auth, result, directory, cancel, now, effects)
            .await
    }

    /// Reconciles and reports a completed logout without leaking token detail.
    pub async fn apply_logout_result<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        result: LogoutResult,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        if auth.credential_source() == Some(CredentialSource::TrogonaiLogin) {
            effects.forget_source().await;
        }
        let changed = auth.reconcile_after_trogonai_login_logout(directory, cancel).await?;
        self.apply_credential_change(auth, changed, now, effects);
        let (tone, body) = if result.local_durability_failed {
            (
                NoticeTone::Warning,
                "Could not confirm durable trogonai-agent logout. The active source was recalculated.",
            )
        } else if result.session_deleted {
            (NoticeTone::Neutral, "Signed out of trogonai.")
        } else {
            (NoticeTone::Neutral, "No trogonai-agent login session found.")
        };
        self.write_auth_notice(effects, tone, body).await?;
        if result.remote_revocation_failed {
            self.write_auth_notice(effects, NoticeTone::Warning, REMOTE_REVOCATION_WARNING)
                .await?;
        }
        Ok(())
    }

    /// Refreshes a login credential, retrying the crossed-readiness boundary.
    pub async fn prepare_prompt_credential<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
        effects: &mut E,
    ) -> Result<bool, Error<E::Error>> {
        for _ in 0..2 {
            match auth.refresh_trogonai_login_if_needed(directory, cancel, now).await {
                Ok(changed) => self.apply_credential_change(auth, changed, now, effects),
                Err(error) => {
                    return self
                        .recover_prompt_refresh_failure(auth, picker, directory, now, effects, &error)
                        .await;
                }
            }
            if auth.gateway_credential(now).is_some() {
                return Ok(true);
            }
        }
        self.recover_prompt_refresh_failure(
            auth,
            picker,
            directory,
            now,
            effects,
            &trogonai_harness_auth::SelectionError::SessionGone,
        )
        .await
    }

    async fn recover_prompt_refresh_failure<E: Effects>(
        self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &(impl CredentialDirectory + ?Sized),
        _now: UnixMillis,
        effects: &mut E,
        _error: &trogonai_harness_auth::SelectionError,
    ) -> Result<bool, Error<E::Error>> {
        auth.record_refresh_failure();
        auth.refresh_source_inventory(directory).await;
        picker.open(auth);
        let body = format!(
            "{}.\nChoose another source below.",
            FailureSnapshot::refresh_failed(CredentialSource::TrogonaiLogin).render_text()
        );
        effects
            .write_notice(notice(NoticeTone::Error, body))
            .await
            .map_err(Error::Effects)?;
        effects.request_render(AuthRender::Footer);
        Ok(false)
    }

    fn apply_credential_change<E: Effects>(self, auth: &AuthRuntime, changed: bool, now: UnixMillis, effects: &mut E) {
        if changed {
            effects.credential_changed(auth, now);
        }
    }

    async fn write_team_error<E: Effects>(
        self,
        effects: &mut E,
        error: &TeamChangeError,
    ) -> Result<(), Error<E::Error>> {
        let body = match error {
            TeamChangeError::SessionChanged => {
                "The trogonai-agent login session changed before the team could be saved."
            }
            TeamChangeError::InvalidSelection | TeamChangeError::Store(_) => {
                "Could not change the Vercel team. The current team is unchanged."
            }
        };
        self.say(effects, NoticeTone::Error, body).await
    }

    async fn write_auth_notice<E: Effects>(
        self,
        effects: &mut E,
        tone: NoticeTone,
        body: impl Into<String>,
    ) -> Result<(), Error<E::Error>> {
        effects.write_notice(notice(tone, body)).await.map_err(Error::Effects)?;
        effects.request_render(AuthRender::FirstFrame);
        effects.flush_before_external_work().await.map_err(Error::Effects)
    }

    async fn say<E: Effects>(
        self,
        effects: &mut E,
        tone: NoticeTone,
        body: impl Into<String>,
    ) -> Result<(), Error<E::Error>> {
        effects.write_notice(notice(tone, body)).await.map_err(Error::Effects)
    }
}

/// What a person is told when a sign-in could not be started.
#[must_use]
pub fn login_error_notice(error: &PrepareError) -> SemanticNotice {
    let (tone, body) = match error {
        PrepareError::OAuth(trogonai_harness_auth::OAuthError::AccessDenied) => (
            NoticeTone::Error,
            "Vercel sign-in was denied. The current credential is unchanged.",
        ),
        PrepareError::OAuth(trogonai_harness_auth::OAuthError::ExpiredToken) => (
            NoticeTone::Warning,
            "The Vercel sign-in code expired. The current credential is unchanged; run /login to try again.",
        ),
        _ => (
            NoticeTone::Error,
            "Vercel sign-in failed. The current credential is unchanged.",
        ),
    };
    notice(tone, body)
}

/// What a person is told when a sign-in ended without a session.
#[must_use]
pub fn sign_in_failure_notice(error: &trogonai_harness_auth::SignInError) -> SemanticNotice {
    let (tone, body) = match error {
        trogonai_harness_auth::SignInError::Poll(trogonai_harness_auth::PollError::OAuth(
            trogonai_harness_auth::OAuthError::AccessDenied,
        )) => (
            NoticeTone::Error,
            "Vercel sign-in was denied. The current credential is unchanged.",
        ),
        trogonai_harness_auth::SignInError::Poll(
            trogonai_harness_auth::PollError::OAuth(trogonai_harness_auth::OAuthError::ExpiredToken)
            | trogonai_harness_auth::PollError::TimedOut,
        ) => (
            NoticeTone::Warning,
            "The Vercel sign-in code expired. The current credential is unchanged; run /login to try again.",
        ),
        _ => (
            NoticeTone::Error,
            "Vercel sign-in failed. The current credential is unchanged.",
        ),
    };
    notice(tone, body)
}

fn notice(tone: NoticeTone, body: impl Into<String>) -> SemanticNotice {
    SemanticNotice::new(TOPIC, tone, body)
}

#[cfg(test)]
mod tests;
