//! What a running session knows about the credential it is using.
//!
//! Nothing here reads a clock, a file or a network. The moment is a parameter,
//! which is what lets an expiry be tested by naming one rather than by waiting,
//! and replacing the credential is something the caller does with a credential
//! it has already resolved.

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::{Credential, CredentialSource, UnixMillis};

use crate::credential_failure::{CredentialFailure, CredentialFailureEpisode, RecordCredentialFailureOptions};
use crate::credentials::{
    AuthMode, CatalogAccess, CredentialError, CredentialResolver, SelectedCredential, StoredKeyReadStatus,
    TrogonaiLoginReadStatus, catalog_access_after_refresh_failure, catalog_access_at, source_refreshable,
};
use crate::picker::{CREDENTIAL_SOURCE_ORDER, SourceSet, View};
use crate::status::AuthStatus;
use crate::teams::SelectedTeam;
use crate::workers::{
    AuthWorkers, InventoryRefreshAction, InventoryRefreshResult, InventoryRefreshStart, PromptCredentialRefreshPoll,
    PromptCredentialRefreshStart, ProviderPreparationResult, ProviderPreparationStart, SourceInventory,
    detect_source_inventory,
};
pub use crate::workers::{CredentialDirectory, SourceInventoryProbe};

/// The credential a gateway request goes out with.
///
/// Borrowed from the session rather than copied out of it: the token is a
/// secret with one owner, and a copy is one more place it has to be scrubbed
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatewayCredential<'session> {
    /// The token itself.
    pub api_key: &'session Credential,
    /// The team the request is made on behalf of.
    pub gateway_team: Option<&'session str>,
    /// Where the token came from.
    pub source: CredentialSource,
}

/// The credential a session is running on, and what is known about the rest.
#[derive(Debug, Default)]
pub struct AuthRuntime {
    selected: Option<SelectedCredential>,
    refresh_failure_source: Option<CredentialSource>,
    credential_failure: Option<CredentialFailureEpisode>,
    inventory: SourceSet,
    unavailable: SourceSet,
    trogonai_login_session_available: bool,
    stored_key_status: StoredKeyReadStatus,
    trogonai_login_status: TrogonaiLoginReadStatus,
    onboarding_skipped: bool,
    pub(crate) workers: AuthWorkers,
}

impl AuthRuntime {
    /// A session with nothing signed in.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The credential a request made now would go out with.
    ///
    /// Answers with nothing for a credential past its deadline, which is not
    /// the same as having none: what has to happen next is a renewal rather
    /// than a sign-in, and [`Self::credential_source`] still names the source
    /// that has to do it.
    #[must_use]
    pub fn gateway_credential(&self, now: UnixMillis) -> Option<GatewayCredential<'_>> {
        let credential = self.selected.as_ref()?;
        if credential.needs_refresh_at(now) {
            return None;
        }
        Some(GatewayCredential {
            api_key: &credential.token,
            gateway_team: credential.gateway_team(),
            source: credential.source,
        })
    }

    /// The token a request made now would carry.
    #[must_use]
    pub fn api_key(&self, now: UnixMillis) -> Option<&Credential> {
        Some(self.gateway_credential(now)?.api_key)
    }

    /// The team a request made now would be made on behalf of.
    #[must_use]
    pub fn gateway_team(&self, now: UnixMillis) -> Option<&str> {
        self.gateway_credential(now)?.gateway_team
    }

    /// Which source the credential in use came from.
    #[must_use]
    pub fn credential_source(&self) -> Option<CredentialSource> {
        Some(self.selected.as_ref()?.source)
    }

    /// The account id of the credential in use, when it named one.
    #[must_use]
    pub fn account_id(&self) -> Option<&str> {
        self.selected.as_ref()?.account_id()
    }

    /// Sources whose storage could not be read on the last inventory look.
    #[must_use]
    pub const fn unavailable_sources(&self) -> SourceSet {
        self.unavailable
    }

    /// Whether provider preparation is still running.
    #[must_use]
    pub fn provider_preparation_pending(&self) -> bool {
        self.workers.provider_preparation_pending()
    }

    /// Whether a source-inventory refresh is still running.
    #[must_use]
    pub fn source_inventory_refresh_active(&self) -> bool {
        self.workers.source_inventory_refresh_active()
    }

    /// Applies one detected inventory to the session.
    pub fn apply_source_inventory(&mut self, inventory: SourceInventory) {
        self.inventory = inventory.available;
        self.unavailable = inventory.unavailable;
        self.trogonai_login_session_available = inventory.available.contains(CredentialSource::TrogonaiLogin);
        if !inventory.available.contains(CredentialSource::StoredKey)
            && !inventory.unavailable.contains(CredentialSource::StoredKey)
        {
            self.stored_key_status = StoredKeyReadStatus::NotFound;
        }
        if !inventory.available.contains(CredentialSource::TrogonaiLogin)
            && !inventory.unavailable.contains(CredentialSource::TrogonaiLogin)
        {
            self.trogonai_login_status = TrogonaiLoginReadStatus::Absent;
        }
        if let Some(source) = self.credential_source() {
            if source != CredentialSource::HostManaged && !inventory.unavailable.contains(source) {
                self.inventory.insert(source);
            }
        } else if let Some(failure) = self.credential_failure()
            && !inventory.available.contains(failure.source())
            && !inventory.unavailable.contains(failure.source())
        {
            self.credential_failure = None;
        }
    }

    /// Whether the credential in use has to be renewed before it is sent again.
    #[must_use]
    pub fn credential_needs_refresh(&self, now: UnixMillis) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|credential| credential.needs_refresh_at(now))
    }

    /// What the model catalog may be asked for.
    ///
    /// A renewal that failed outranks the credential still sitting here,
    /// because that credential is the one renewing did not fix.
    #[must_use]
    pub fn catalog_access(&self, now: UnixMillis) -> CatalogAccess<'_> {
        if let Some(failure) = self.credential_failure() {
            return catalog_access_after_refresh_failure(failure.source());
        }
        if let Some(source) = self.refresh_failure_source {
            return catalog_access_after_refresh_failure(source);
        }
        catalog_access_at(self.selected.as_ref(), now)
    }

    /// Records recovery state even when silent.
    ///
    /// Answers `true` only when claiming the first requested notice of this
    /// failure episode. The source must be the one in use; a session with
    /// nothing signed in has no failure to record.
    pub fn record_credential_failure(
        &mut self,
        failure: CredentialFailure,
        options: RecordCredentialFailureOptions,
    ) -> bool {
        debug_assert_eq!(self.credential_source(), Some(failure.source()));
        if self.credential_source() != Some(failure.source()) {
            return false;
        }
        let same_failure = self.credential_failure.is_some_and(|episode| {
            episode.failure().source() == failure.source() && episode.failure().reason() == failure.reason()
        });
        if !same_failure {
            self.credential_failure = Some(CredentialFailureEpisode::new(failure));
        }
        let Some(episode) = self.credential_failure.as_mut() else {
            return false;
        };
        if !options.notify || episode.notice_claimed() {
            return false;
        }
        episode.claim_notice();
        true
    }

    /// The failure blocking recovery for the credential in use, if any.
    ///
    /// Only the selected source is concerned: a failure recorded for a source
    /// that is no longer in use is not returned.
    #[must_use]
    pub fn credential_failure(&self) -> Option<CredentialFailure> {
        let episode = self.credential_failure?;
        (self.credential_source() == Some(episode.failure().source())).then_some(episode.failure())
    }

    /// Records that renewing the credential in use did not work.
    pub fn record_refresh_failure(&mut self) {
        self.refresh_failure_source = self.credential_source();
    }

    /// How the runtime is signed in, as much of it as is safe to show.
    ///
    /// Says nothing about the saved key: this is a report on the credential
    /// that answered, and what reading the store came to belongs to the
    /// resolution that read it.
    #[must_use]
    pub fn status(&self, now: UnixMillis) -> AuthStatus {
        let Some(credential) = self.selected.as_ref() else {
            return AuthStatus::new();
        };
        let mut status = AuthStatus::from_source(credential.source);
        if credential.needs_refresh_at(now) {
            status = status.expired();
        }
        if let Some(team) = credential.display_team() {
            status = status.with_team(team);
        }
        status
    }

    /// What the auth screen says about this session.
    #[must_use]
    pub fn view(&self) -> View {
        let active_source = self.credential_source();
        let mut available_inactive_sources = self.inventory;
        if let Some(source) = active_source {
            available_inactive_sources.remove(source);
        }
        View {
            active_source,
            available_inactive_sources,
            selected_team: self
                .selected
                .as_ref()
                .and_then(|credential| credential.gateway_team().map(str::to_owned)),
            refreshable: active_source.is_some_and(source_refreshable),
            stored_key_status: self.stored_key_status,
            onboarding_skipped: self.onboarding_skipped,
        }
    }

    /// Records what starting up found, which no later resolution repeats.
    pub const fn record_startup_status(&mut self, stored_key_status: StoredKeyReadStatus, onboarding_skipped: bool) {
        self.stored_key_status = stored_key_status;
        self.onboarding_skipped = onboarding_skipped;
    }

    /// Records that the person passed on the first-run picker.
    pub const fn skip_onboarding(&mut self) {
        self.onboarding_skipped = true;
    }

    /// Moves a resolved credential into this session.
    ///
    /// Answers whether anything a request or a screen depends on changed: the
    /// source, the token, the team a request is made on behalf of, or the
    /// deadline. A credential that differs only in the team it names by its
    /// other name is not a change, because nothing above can tell.
    ///
    /// Adopting clears a recorded renewal failure, because the credential the
    /// failure was about is no longer the one in use.
    pub fn adopt(&mut self, credential: SelectedCredential) -> bool {
        let changed = self.selected.as_ref().is_none_or(|selected| {
            selected.source != credential.source
                || selected.token != credential.token
                || selected.gateway_team() != credential.gateway_team()
                || selected.refresh_after != credential.refresh_after
        });
        let source = credential.source;
        self.selected = Some(credential);
        self.refresh_failure_source = None;
        self.credential_failure = None;
        self.inventory.insert(source);
        if source == CredentialSource::StoredKey {
            self.stored_key_status = StoredKeyReadStatus::NotAttempted;
        }
        changed
    }

    /// Names the team the credential in use is spent on behalf of.
    ///
    /// Only a signed-in session has a team to choose, so anything else answers that nothing
    /// changed.
    pub fn adopt_team(&mut self, team: &SelectedTeam) -> bool {
        let Some(credential) = self.selected.as_mut() else {
            return false;
        };
        if credential.source != CredentialSource::TrogonaiLogin {
            return false;
        }
        let changed =
            credential.team_id.as_deref() != Some(team.id()) || credential.team_slug.as_deref() != Some(team.slug());
        credential.team_id = Some(team.id().to_owned());
        credential.team_slug = Some(team.slug().to_owned());
        changed
    }

    /// Which sources hold a credential, as the last look found.
    #[must_use]
    pub const fn source_inventory(&self) -> SourceSet {
        self.inventory
    }

    /// Whether there is a signed-in session on this machine at all.
    ///
    /// Not the same as the inventory holding [`CredentialSource::TrogonaiLogin`]:
    /// the inventory always names the source in use, even one that came from
    /// somewhere the last look could not find it again, and the auth screen
    /// offers changing team only when there really is a session behind it.
    #[must_use]
    pub const fn trogonai_login_session_available(&self) -> bool {
        self.trogonai_login_session_available
    }

    /// Looks again at which sources hold a credential.
    ///
    /// Cannot fail: a source that cannot be read is one that is not being
    /// offered, which is an answer rather than a problem. The source in use is
    /// always in the result, because a credential that is working is not made
    /// unavailable by a store that has stopped answering.
    pub async fn refresh_source_inventory(&mut self, directory: &(impl CredentialDirectory + ?Sized)) {
        if let Ok(inventory) = detect_source_inventory(directory).await {
            self.apply_source_inventory(inventory);
        }
    }

    /// Starts probing source inventory on a worker thread.
    pub fn begin_source_inventory_refresh<F>(
        &mut self,
        action: InventoryRefreshAction,
        tracer: &trogonai_harness_host::Tracer,
        work: F,
    ) -> InventoryRefreshStart
    where
        F: FnOnce(trogonai_harness_host::CancelToken) -> Result<SourceInventory, CredentialError> + Send + 'static,
    {
        self.workers.begin_source_inventory_refresh(action, tracer, work)
    }

    /// Takes a finished inventory refresh once.
    #[must_use]
    pub fn take_source_inventory_refresh(&mut self) -> Option<InventoryRefreshResult> {
        let (action, inventory) = self.workers.take_source_inventory_refresh()?;
        Some(match inventory {
            Ok(inventory) => {
                self.apply_source_inventory(inventory);
                InventoryRefreshResult::Ready(action)
            }
            Err(_) => InventoryRefreshResult::Failed(action),
        })
    }

    /// Starts provider preparation when none is already running.
    pub fn begin_provider_preparation<F>(
        &mut self,
        tracer: &trogonai_harness_host::Tracer,
        work: F,
    ) -> ProviderPreparationStart
    where
        F: FnOnce(trogonai_harness_host::CancelToken) -> ProviderPreparationResult + Send + 'static,
    {
        self.workers.begin_provider_preparation(tracer, work)
    }

    /// Requests cancellation of in-flight provider preparation.
    pub fn cancel_provider_preparation(&mut self, tracer: &trogonai_harness_host::Tracer) -> bool {
        self.workers.cancel_provider_preparation(tracer)
    }

    /// Takes a finished provider-preparation result once.
    #[must_use]
    pub fn take_provider_preparation(&mut self) -> Option<ProviderPreparationResult> {
        self.workers.take_provider_preparation()
    }

    /// Abandons in-flight provider preparation and joins its worker.
    pub fn stop_provider_preparation(&mut self) {
        self.workers.stop_provider_preparation();
    }

    /// Starts renewing the credential in use before a prompt, when needed.
    pub fn begin_prompt_credential_refresh<F>(&mut self, auth_mode: AuthMode, work: F) -> PromptCredentialRefreshStart
    where
        F: FnOnce(trogonai_harness_host::CancelToken) -> Result<Option<SelectedCredential>, CredentialError>
            + Send
            + 'static,
    {
        if auth_mode == AuthMode::HostManaged {
            return PromptCredentialRefreshStart::NotNeeded;
        }
        let Some(source) = self.credential_source() else {
            return PromptCredentialRefreshStart::NotNeeded;
        };
        if !source_refreshable(source) {
            return PromptCredentialRefreshStart::NotNeeded;
        }
        self.workers.begin_prompt_credential_refresh(work)
    }

    /// Polls the prompt-credential refresh worker.
    #[must_use]
    pub fn poll_prompt_credential_refresh(&mut self) -> PromptCredentialRefreshPoll {
        let source = self.credential_source().unwrap_or(CredentialSource::TrogonaiLogin);
        self.workers.poll_prompt_credential_refresh(source)
    }

    /// Cancels and joins an in-flight prompt-credential refresh.
    pub fn cancel_prompt_credential_refresh(&mut self) {
        self.workers.cancel_prompt_credential_refresh();
    }

    /// Signs in with one named source, ignoring precedence.
    ///
    /// Answers with nothing when that source has nothing to offer, and
    /// otherwise with whether anything a request or a screen depends on
    /// changed.
    ///
    /// # Errors
    ///
    /// [`SelectionError`] when reading the source failed, or when it answered
    /// with a credential belonging to a different source.
    pub async fn select_source(
        &mut self,
        source: CredentialSource,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
    ) -> Result<Option<bool>, SelectionError> {
        let Some(credential) = directory.load_source(source, cancel).await? else {
            return Ok(None);
        };
        if credential.source != source {
            return Err(SelectionError::SourceMismatch {
                asked: source,
                answered: credential.source,
            });
        }
        Ok(Some(self.adopt(credential)))
    }

    /// Renews the signed-in session when it is the credential in use.
    ///
    /// A session that is still good is read back and adopted, which is how a
    /// team chosen elsewhere arrives here. Anything other than a signed-in
    /// session answers that nothing changed.
    ///
    /// # Errors
    ///
    /// [`SelectionError`] when the session is past its deadline and there is no
    /// longer a session to renew it from, which is the one case where carrying
    /// on would mean sending a token that is known to be dead.
    pub async fn refresh_trogonai_login_if_needed(
        &mut self,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
        now: UnixMillis,
    ) -> Result<bool, SelectionError> {
        if self.credential_source() != Some(CredentialSource::TrogonaiLogin) {
            return Ok(false);
        }
        match self
            .select_source(CredentialSource::TrogonaiLogin, directory, cancel)
            .await?
        {
            Some(changed) => Ok(changed),
            None if self.credential_needs_refresh(now) => Err(SelectionError::SessionGone),
            None => Ok(false),
        }
    }

    /// Works down precedence again after the signed-in session is signed out.
    ///
    /// A session that was running on something else keeps running on it, and
    /// only the inventory is looked at again. Answers whether anything had to
    /// be done, which is whether the session it signed out of was the one in
    /// use.
    ///
    /// # Errors
    ///
    /// [`SelectionError`] when reading one of the remaining sources failed.
    pub async fn reconcile_after_trogonai_login_logout(
        &mut self,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
    ) -> Result<bool, SelectionError> {
        if self.credential_source() != Some(CredentialSource::TrogonaiLogin) {
            self.refresh_source_inventory(directory).await;
            return Ok(false);
        }
        self.selected = None;
        self.refresh_failure_source = None;
        self.credential_failure = None;
        self.select_first_available(directory, cancel).await?;
        Ok(true)
    }

    /// Looks again after a Codex subscription is signed out.
    ///
    /// Answers whether anything had to be done: the subscription was in use, or
    /// the inventory still named it before the look.
    pub async fn reconcile_after_chatgpt_logout(&mut self, directory: &(impl CredentialDirectory + ?Sized)) -> bool {
        self.reconcile_after_subscription_logout(CredentialSource::ChatgptSubscription, directory)
            .await
    }

    /// Looks again after a Grok subscription is signed out.
    pub async fn reconcile_after_grok_logout(&mut self, directory: &(impl CredentialDirectory + ?Sized)) -> bool {
        self.reconcile_after_subscription_logout(CredentialSource::GrokSubscription, directory)
            .await
    }

    /// Takes the first source in precedence order that has anything to offer.
    ///
    /// A source the inventory named but that has since gone quiet is dropped
    /// from the inventory rather than tried again, so what is left is what a
    /// screen may still offer. Ending up with nothing puts the first-run picker
    /// back, because a session with no credential is one that has not been set
    /// up yet.
    async fn select_first_available(
        &mut self,
        directory: &(impl CredentialDirectory + ?Sized),
        cancel: &CancelToken,
    ) -> Result<bool, SelectionError> {
        self.refresh_source_inventory(directory).await;
        for source in CREDENTIAL_SOURCE_ORDER {
            if !self.inventory.contains(source) {
                continue;
            }
            if self.select_source(source, directory, cancel).await?.is_some() {
                return Ok(true);
            }
            self.inventory.remove(source);
        }
        self.onboarding_skipped = false;
        Ok(false)
    }

    async fn reconcile_after_subscription_logout(
        &mut self,
        source: CredentialSource,
        directory: &(impl CredentialDirectory + ?Sized),
    ) -> bool {
        let was_available = self.inventory.contains(source);
        let was_active = self.credential_source() == Some(source);
        if was_active {
            self.selected = None;
            self.refresh_failure_source = None;
            self.credential_failure = None;
        }
        self.refresh_source_inventory(directory).await;
        was_active || was_available
    }
}

#[async_trait]
impl CredentialDirectory for CredentialResolver<'_> {
    async fn source_exists(&self, source: CredentialSource) -> bool {
        Self::source_exists(self, source).await.unwrap_or(false)
    }

    async fn probe_source(&self, source: CredentialSource) -> SourceInventoryProbe {
        match Self::source_exists(self, source).await {
            Ok(true) => SourceInventoryProbe::Present,
            Ok(false) => SourceInventoryProbe::Absent,
            Err(CredentialError::StorageUnavailable) => SourceInventoryProbe::Unavailable,
            Err(CredentialError::Secrets(_)) if source == CredentialSource::StoredKey => {
                SourceInventoryProbe::Unavailable
            }
            Err(_) => SourceInventoryProbe::Absent,
        }
    }

    async fn load_source(
        &self,
        source: CredentialSource,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        Self::load_source(self, source, cancel).await
    }
}

/// Why signing in with a source did not happen.
#[derive(Debug, thiserror::Error)]
pub enum SelectionError {
    /// The source is there but reading it did not come back with a credential.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// A source answered with a credential belonging to somewhere else.
    #[error("asked {asked} for a credential and was answered with one from {answered}")]
    SourceMismatch {
        /// The source that was asked.
        asked: CredentialSource,
        /// The source the credential that came back says it is from.
        answered: CredentialSource,
    },
    /// The signed-in session is past its deadline and is no longer there to
    /// renew from.
    #[error("the signed-in session expired and there is no session left to renew it")]
    SessionGone,
}

#[cfg(test)]
mod tests;
