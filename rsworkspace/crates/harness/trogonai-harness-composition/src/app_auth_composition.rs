//! Authentication forwards kept on the interactive application root.

use std::borrow::Cow;

use trogonai_harness_auth::configured_credentials::{
    ConfiguredProviderCredentials, credential_remedy, missing_credential_help,
};
use trogonai_harness_auth::{
    AuthMode, AuthRuntime, CredentialDirectory, MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE,
    MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE, MISSING_INTERACTIVE_CREDENTIAL_MESSAGE, PickerRuntime,
    PromptCredentialRefreshPoll, PromptCredentialRefreshStart, ProviderCredentialSelection, source_label,
    source_refreshable,
};
use trogonai_harness_host::{Capability, RuntimeProfile, Tracer, trace_log};
use trogonai_harness_types::{CredentialSource, NoticeTone, ProviderId, SemanticNotice};

use crate::app_pending_submission_runtime::CredentialReadiness;
use crate::constants::AUTH_TRACE_SCOPE;
use trogonai_harness_interaction::app_provider_runtime::{HasProviderSelection, provider};

/// Application effects authentication composition may require.
#[async_trait::async_trait(?Send)]
pub trait AuthCompositionApplication: HasProviderSelection {
    /// Failure returned by an application-owned effect.
    type Error: std::fmt::Display;

    /// Whether the host owns authentication end to end.
    fn auth_mode(&self) -> AuthMode;

    /// The host profile governing native auth surfaces.
    fn runtime_profile(&self) -> RuntimeProfile;

    /// Writes one semantic notice.
    async fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Requests a footer repaint.
    fn request_footer_render(&mut self);

    /// Cancels in-flight prompt credential refresh.
    fn cancel_prompt_credential_refresh(&mut self, auth: &mut AuthRuntime);

    /// Resets cached model ids after a provider route change.
    fn reset_model_cache_for_provider_change(&mut self);

    /// Clears the model cache after a new credential is selected.
    fn reset_model_cache(&mut self);

    /// Invalidates values derived from the active credential.
    fn credential_changed(&mut self, auth: &AuthRuntime);

    /// Opens onboarding when gateway credentials are missing.
    async fn open_onboarding_picker(
        &mut self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &dyn CredentialDirectory,
    ) -> Result<(), Self::Error>;

    /// Ensures a credential source is selected before a prompt runs.
    async fn ensure_prompt_credential(
        &mut self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &dyn CredentialDirectory,
    ) -> Result<bool, Self::Error>;

    /// Prepares the selected credential for an immediate prompt turn.
    async fn prepare_prompt_credential(
        &mut self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &dyn CredentialDirectory,
    ) -> Result<bool, Self::Error>;

    /// Loads merged settings to recover a stored gateway credential source.
    async fn preferred_gateway_credential_source(&self) -> Result<Option<CredentialSource>, Self::Error>;

    /// Begins provider-picker inventory refresh for `/provider`.
    async fn begin_provider_picker_inventory_refresh(&mut self) -> Result<(), Self::Error>;

    /// Whether provider preparation is still running.
    fn provider_preparation_pending(&self, auth: &AuthRuntime) -> bool;

    /// Starts renewing the credential in use before a prompt, when needed.
    fn begin_prompt_credential_refresh(&mut self, auth: &mut AuthRuntime) -> PromptCredentialRefreshStart;

    /// Polls the prompt-credential refresh worker.
    fn poll_prompt_credential_refresh(&mut self, auth: &mut AuthRuntime) -> PromptCredentialRefreshPoll;

    /// Adopts one prepared credential and reports whether dependent state changed.
    fn adopt_prepared_credential(
        &mut self,
        auth: &mut AuthRuntime,
        credential: trogonai_harness_auth::SelectedCredential,
    ) -> bool;

    /// Recovers from one refresh failure by reopening the picker.
    async fn recover_prompt_credential_refresh_failure(
        &mut self,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &dyn CredentialDirectory,
        source: CredentialSource,
    ) -> Result<(), Self::Error>;

    /// Selects the credential appropriate for the active provider route.
    async fn select_provider_credential(
        &mut self,
        auth: &mut AuthRuntime,
        provider: ProviderId,
        preferred: Option<CredentialSource>,
        directory: &dyn CredentialDirectory,
    ) -> Result<ProviderCredentialSelection, Self::Error>;
}

/// Authentication composition at the application root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Runtime;

impl Runtime {
    /// Restores session credentials after hydration without starting background work.
    ///
    /// # Errors
    ///
    /// Returns the first application effect error while writing notices.
    pub async fn restore_session_credential<A: AuthCompositionApplication>(
        app: &mut A,
        auth: &mut AuthRuntime,
        _picker: &mut PickerRuntime,
        directory: &dyn CredentialDirectory,
        tracer: &Tracer,
        previous_provider: ProviderId,
    ) -> Result<(), A::Error> {
        if app.runtime_profile() == RuntimeProfile::WASM {
            return Ok(());
        }
        if app.auth_mode() == AuthMode::HostManaged {
            return Ok(());
        }
        let active_provider = provider(app);
        if previous_provider != active_provider {
            app.cancel_prompt_credential_refresh(auth);
            app.reset_model_cache_for_provider_change();
        }
        let preferred = if active_provider == ProviderId::Gateway {
            app.preferred_gateway_credential_source().await?
        } else {
            None
        };
        let selection = match app
            .select_provider_credential(auth, active_provider, preferred, directory)
            .await
        {
            Ok(selection) => selection,
            Err(error) => {
                trace_log!(
                    tracer,
                    AUTH_TRACE_SCOPE,
                    "resumed credential preference load failed err={error}"
                );
                app.write_domain_notice(SemanticNotice::new(
                    "auth",
                    NoticeTone::Error,
                    "Could not load authentication settings for the resumed session. Check user settings and retry.",
                ))
                .await?;
                app.request_footer_render();
                return Ok(());
            }
        };
        match selection {
            ProviderCredentialSelection::Selected => app.reset_model_cache(),
            ProviderCredentialSelection::Unchanged => {}
            ProviderCredentialSelection::Missing => {
                let body = missing_credential_message(active_provider);
                app.write_domain_notice(SemanticNotice::new("auth", NoticeTone::Warning, body))
                    .await?;
            }
            ProviderCredentialSelection::Failed(failure) => {
                let classified = trogonai_harness_auth::classify_credential_failure(failure.source, &failure.error);
                let message = trogonai_harness_auth::preparation_error(classified)
                    .and_then(trogonai_harness_auth::preparation_failure_notice)
                    .unwrap_or("Authentication is unavailable. Run /provider to repair this source.");
                trace_log!(
                    tracer,
                    AUTH_TRACE_SCOPE,
                    "resumed credential unavailable source={} err={failure:?}",
                    failure.source
                );
                let body = format!("{}: {message}", source_label(failure.source));
                app.write_domain_notice(SemanticNotice::new("auth", NoticeTone::Error, body))
                    .await?;
            }
        }
        app.request_footer_render();
        Ok(())
    }

    /// Collects prompt credentials while a pending turn waits to queue.
    ///
    /// # Errors
    ///
    /// Returns the first application effect error from credential admission.
    pub async fn collect_pending_prompt_credential<A: AuthCompositionApplication>(
        app: &mut A,
        auth: &mut AuthRuntime,
        picker: &mut PickerRuntime,
        directory: &dyn CredentialDirectory,
    ) -> Result<CredentialReadiness, A::Error> {
        if app.provider_preparation_pending(auth) {
            return Ok(CredentialReadiness::Pending);
        }
        if app.runtime_profile() == RuntimeProfile::WASM {
            return if app.ensure_prompt_credential(auth, picker, directory).await? {
                Ok(CredentialReadiness::Current)
            } else {
                Ok(CredentialReadiness::Rejected)
            };
        }
        if !app.ensure_prompt_credential(auth, picker, directory).await? {
            return Ok(CredentialReadiness::Rejected);
        }
        let Some(source) = auth.credential_source() else {
            return Ok(CredentialReadiness::Rejected);
        };
        if !source_refreshable(source) {
            return Ok(if auth.gateway_credential(now()).is_some() {
                CredentialReadiness::Current
            } else {
                CredentialReadiness::Rejected
            });
        }
        match app.poll_prompt_credential_refresh(auth) {
            PromptCredentialRefreshPoll::Idle => Ok(match app.begin_prompt_credential_refresh(auth) {
                PromptCredentialRefreshStart::Started | PromptCredentialRefreshStart::Pending => {
                    CredentialReadiness::Pending
                }
                PromptCredentialRefreshStart::NotNeeded => {
                    if auth.gateway_credential(now()).is_some() {
                        CredentialReadiness::Current
                    } else {
                        CredentialReadiness::Rejected
                    }
                }
                PromptCredentialRefreshStart::Failed => {
                    if app.prepare_prompt_credential(auth, picker, directory).await? {
                        CredentialReadiness::Current
                    } else {
                        CredentialReadiness::Rejected
                    }
                }
            }),
            PromptCredentialRefreshPoll::Pending => Ok(CredentialReadiness::Pending),
            PromptCredentialRefreshPoll::Failed { source, error } => {
                app.recover_prompt_credential_refresh_failure(auth, picker, directory, source)
                    .await?;
                let _ = error;
                Ok(CredentialReadiness::Rejected)
            }
            PromptCredentialRefreshPoll::Ready(credential) => {
                // The refresh was started for the source selected when it
                // began. If the user has since picked a different provider
                // or model, `auth.credential_source()` already moved on; a
                // refresh result resolved for the stale source must be
                // dropped here, not adopted over the newer selection.
                if auth.credential_source() != Some(credential.source) {
                    return Ok(if auth.gateway_credential(now()).is_some() {
                        CredentialReadiness::Current
                    } else {
                        CredentialReadiness::Pending
                    });
                }
                let changed = app.adopt_prepared_credential(auth, credential);
                if changed {
                    app.credential_changed(auth);
                }
                Ok(if auth.gateway_credential(now()).is_some() {
                    CredentialReadiness::Current
                } else {
                    CredentialReadiness::Pending
                })
            }
        }
    }

    /// Opens the provider picker on native hosts.
    ///
    /// # Errors
    ///
    /// Returns the first application effect error while writing notices or
    /// starting inventory refresh.
    pub async fn run_provider_command<A: AuthCompositionApplication>(app: &mut A) -> Result<(), A::Error> {
        if !app.runtime_profile().allows(Capability::NativeAuth) {
            app.write_domain_notice(SemanticNotice::new(
                "auth",
                NoticeTone::Warning,
                "API key setup is unavailable in this WASM session.",
            ))
            .await?;
            return Ok(());
        }
        app.begin_provider_picker_inventory_refresh().await
    }
}

/// What the interactive app says when a prompt for `provider` finds no
/// credential.
///
/// A configured provider that reads a key names that key and how to give it,
/// the same text `trogonai-agent ask` and `doctor` print, because signing in
/// to the gateway would leave it no better off. Every other route keeps its
/// interactive sign-in text.
#[must_use]
pub fn missing_prompt_credential_message(
    provider: ProviderId,
    configured: &dyn ConfiguredProviderCredentials,
) -> Cow<'static, str> {
    if credential_remedy(provider, configured).is_some() {
        return missing_credential_help(provider, configured);
    }
    Cow::Borrowed(missing_credential_message(provider))
}

/// The notice that refuses a prompt before it is shown as started, when
/// `provider` reads a key and none resolved.
///
/// Returns `None` when the prompt may go ahead: a credential is in hand, or
/// the route is not a configured provider that reads one (the gateway and
/// subscription routes run their own sign-in flow, and a configured provider
/// that sends no key needs none).
#[must_use]
pub fn missing_prompt_credential_refusal(
    provider: ProviderId,
    has_credential: bool,
    configured: &dyn ConfiguredProviderCredentials,
) -> Option<SemanticNotice> {
    if has_credential || credential_remedy(provider, configured).is_none() {
        return None;
    }
    Some(SemanticNotice::new(
        "auth",
        NoticeTone::Warning,
        missing_prompt_credential_message(provider, configured),
    ))
}

fn missing_credential_message(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Gateway => MISSING_INTERACTIVE_CREDENTIAL_MESSAGE,
        ProviderId::Codex => MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE,
        ProviderId::Grok => MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
        ProviderId::Configured(_) => MISSING_INTERACTIVE_CREDENTIAL_MESSAGE,
    }
}

fn now() -> trogonai_harness_types::UnixMillis {
    trogonai_harness_types::UnixMillis::new(0)
}

#[cfg(test)]
#[path = "app_auth_composition_tests.rs"]
mod tests;
