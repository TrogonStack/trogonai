//! Provider activation, team validation, and the failure writers those arms share.
#![expect(
    dead_code,
    reason = "provider login hooks and failure variants are not all wired into activation yet"
)]

use std::io;
use std::rc::Rc;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_auth::credentials::{CredentialError, SelectedCredential, catalog_access_at};
use trogonai_harness_auth::provider_catalog::{self, ProviderEntry};
use trogonai_harness_auth::teams::{SelectedTeam, TeamChangeError, TeamSelection};
use trogonai_harness_auth::{
    AuthMode, CredentialFailureReason, CredentialPreparationError, CredentialResolver, HOST_MANAGED_AUTH_MESSAGE,
    OAuthError, classify_credential_failure,
};
use trogonai_harness_config::Settings;
use trogonai_harness_config::settings_patch::{CredentialSourcePatch, ModelPreferencePatch, UserSettingsPatch};
use trogonai_harness_gateway::model_catalog::{
    AccessLevel, CatalogEntry, CatalogFailureError, CatalogLoader, CatalogOutcome, CatalogRequest, CatalogSource,
    CatalogView,
};
use trogonai_harness_host::{CancelToken, Clock, SecretStore};
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::ProviderBindError;
use trogonai_harness_types::provider::ProviderId;

use super::parse::RunDeps;
use super::run::{write_stderr, write_stdout};
use super::support::select_catalog_model;

/// Whether a team credential can reach an authenticated gateway catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TeamValidationResult {
    /// The candidate credential produced a non-empty picker catalog.
    Accepted,
    /// The candidate was missing, refused, or produced an empty catalog.
    Rejected,
}

/// What [`validate_cli_team_credential`] needs from the run configuration.
pub(crate) struct CliTeamValidationContext<'a> {
    catalog_source: &'a dyn CatalogSource,
    models_path: &'a str,
}

impl<'a> CliTeamValidationContext<'a> {
    /// Builds the validation context the teams arm passes to
    /// [`validate_cli_team_credential`].
    #[must_use]
    pub(crate) const fn new(catalog_source: &'a dyn CatalogSource, models_path: &'a str) -> Self {
        Self {
            catalog_source,
            models_path,
        }
    }
}

/// Checks that a proposed team credential can reach AI Gateway models.
#[must_use]
pub(crate) fn validate_cli_team_credential(
    context: &CliTeamValidationContext<'_>,
    candidate: &SelectedCredential,
    now: UnixMillis,
) -> TeamValidationResult {
    let access = catalog_access_at(Some(candidate), now);
    if access.authorization_credential().is_none() {
        return TeamValidationResult::Rejected;
    }
    let request = CatalogRequest {
        access,
        endpoint: context.models_path,
        view: CatalogView::Picker,
    };
    match block_on(CatalogLoader::new(context.catalog_source).load(&request)) {
        CatalogOutcome::Loaded { catalog, .. } if !catalog.is_empty() => TeamValidationResult::Accepted,
        CatalogOutcome::Loaded { .. } | CatalogOutcome::Failed { .. } => TeamValidationResult::Rejected,
    }
}

/// Builds the candidate credential [`validate_cli_team_credential`] validates.
pub(crate) fn validation_credential_for_team(
    selection: &TeamSelection,
    index: usize,
) -> Result<SelectedCredential, TeamChangeError> {
    let team = selection.teams().get(index).ok_or(TeamChangeError::InvalidSelection)?;
    let session = selection.session();
    Ok(SelectedCredential {
        token: session.access_token.clone(),
        source: CredentialSource::TrogonaiLogin,
        account_id: None,
        team_id: Some(team.id().to_owned()),
        team_slug: Some(team.slug().to_owned()),
        refresh_after: None,
    })
}

/// Validates a team choice, then writes it to the session store.
pub(crate) async fn validate_and_select_team(
    selection: &TeamSelection,
    index: usize,
    context: &CliTeamValidationContext<'_>,
    sessions: &trogonai_harness_auth::SessionStore,
    cancel: &CancelToken,
    now: UnixMillis,
) -> Result<SelectedTeam, ValidateAndSelectTeamError> {
    let candidate = validation_credential_for_team(selection, index)?;
    if validate_cli_team_credential(context, &candidate, now) != TeamValidationResult::Accepted {
        return Err(ValidateAndSelectTeamError::ValidationFailed);
    }
    selection
        .select(sessions, index, cancel)
        .await
        .map_err(ValidateAndSelectTeamError::Change)
}

/// Why [`validate_and_select_team`] could not commit a team choice.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ValidateAndSelectTeamError {
    /// The proposed team could not reach an authenticated gateway catalog.
    #[error("selected team could not access AI Gateway")]
    ValidationFailed,
    /// The session store refused the write.
    #[error(transparent)]
    Change(#[from] TeamChangeError),
}

/// Signs in to one provider route.
pub(crate) fn run_provider_login(provider: ProviderId, login: &RunProviderLoginFn) -> Result<(), ProviderLoginFailure> {
    if matches!(provider, ProviderId::Configured(_)) {
        return Err(ProviderLoginFailure::ConfiguredProviderUsesEnvironmentAuth);
    }
    login(provider)
}

/// Saves a provider route and model preference after catalog validation.
pub(crate) fn activate_provider_selection(
    deps: &RunDeps,
    hooks: &ProviderActivationHooks<'_>,
    target: ProviderId,
    caller: ProviderActivationCaller,
    exact_source: Option<CredentialSource>,
    model: Option<&str>,
) -> bool {
    match activate_provider_selection_fallible(deps, hooks, target, caller, exact_source, model) {
        Ok(selected) => selected,
        Err(ActivateProviderSelectionError::Preparation(error)) => {
            let detail = preparation_failure_from_preparation(error)
                .map(|reason| preparation_failure_text(target, reason))
                .unwrap_or_else(|| format!("{} requires a new sign-in.", provider_catalog::label(&target)));
            let _ = write_provider_activation_error(deps, caller, &detail);
            false
        }
        Err(ActivateProviderSelectionError::Other(_)) => false,
    }
}

/// Why [`activate_provider_selection_fallible`] stopped before saving settings.
#[derive(Debug)]
pub(crate) enum ActivateProviderSelectionError {
    Preparation(CredentialPreparationError),
    Other(String),
}

/// Validates credentials and catalog access, then persists the route choice.
pub(crate) fn activate_provider_selection_fallible(
    deps: &RunDeps,
    hooks: &ProviderActivationHooks<'_>,
    target: ProviderId,
    caller: ProviderActivationCaller,
    exact_source: Option<CredentialSource>,
    model: Option<&str>,
) -> Result<bool, ActivateProviderSelectionError> {
    let settings = match (hooks.load_merged_settings)() {
        Ok(settings) => settings,
        Err(_) => {
            let _ = write_provider_activation_error(deps, caller, "could not load settings");
            return Ok(false);
        }
    };

    if let ProviderId::Configured(_) = target {
        let registry = settings.providers.clone().unwrap_or_default();
        let bound = target.bind(&registry).map_err(|error| match error {
            ProviderBindError::UnknownConfiguredProvider | ProviderBindError::ConfiguredProviderChanged => {
                ActivateProviderSelectionError::Other("ConfiguredModelNotSelected".to_owned())
            }
        })?;
        // A model named on the command wins; then the one saved for this
        // provider; then the one a built-in provider names until one is saved.
        let selected_model = model
            .map(str::to_owned)
            .or_else(|| settings.models.get(bound).map(|model| model.as_str().to_owned()))
            .or_else(|| registry.default_model(bound.label()).map(str::to_owned));
        let Some(selected_model) = selected_model else {
            let id = bound.label();
            let _ = write_provider_activation_error(
                deps,
                caller,
                &format!(
                    "{id} has no default model; name one with \
                     `trogonai-agent provider {id} <model>`"
                ),
            );
            return Ok(false);
        };
        // A model named on the command is checked against what the provider
        // serves, so a typo is refused here rather than by the first turn.
        // A saved or built-in model was already chosen and is not re-asked.
        if let Some(named) = model
            && !named_model_is_served(deps, hooks, caller, target, bound.label(), &registry, named)
        {
            return Ok(false);
        }
        let patch = UserSettingsPatch {
            provider: Some(bound),
            model_preference: Some(
                ModelPreferencePatch::new(bound, selected_model.as_str())
                    .map_err(|error| ActivateProviderSelectionError::Other(error.to_string()))?,
            ),
            ..UserSettingsPatch::default()
        };
        if !(hooks.attempt_user_preferences)(patch) {
            let _ = write_provider_activation_error(deps, caller, "failed to save provider selection");
            return Ok(false);
        }
        if caller == ProviderActivationCaller::ProviderCommand {
            let message = format!("Provider set to {}.\n", bound.label());
            let _ = write_stdout(deps, &message);
        }
        return Ok(true);
    }

    let preferred_source = exact_source.or(settings.credential_source);
    let now = UnixMillis::from_system_time(hooks.clock.now()).unwrap_or(UnixMillis::new(0));

    let mut prepared_credential = if hooks.auth_mode == AuthMode::HostManaged {
        None
    } else {
        match block_on(
            hooks
                .credential_resolver
                .prepare_credential(target, preferred_source, now, hooks.cancel),
        ) {
            Ok(credential) => credential,
            Err(error) => return Err(ActivateProviderSelectionError::Preparation(error)),
        }
    };

    let already_selected = settings.active_provider() == target;
    let has_persisted_model = target == ProviderId::Gateway || settings.models.get(target).is_some();
    if caller == ProviderActivationCaller::ProviderCommand
        && already_selected
        && has_persisted_model
        && (hooks.auth_mode == AuthMode::HostManaged || prepared_credential.is_some())
    {
        let message = match target {
            ProviderId::Gateway => "Gateway is already selected.\n".to_owned(),
            ProviderId::Codex => "Codex is already selected.\n".to_owned(),
            ProviderId::Grok => "Grok is already selected.\n".to_owned(),
            ProviderId::Configured(_) => format!("{} is already selected.\n", target.label()),
        };
        let _ = write_stdout(deps, &message);
        return Ok(true);
    }

    let mut performed_login = None;
    if hooks.auth_mode == AuthMode::Local
        && prepared_credential.is_none()
        && ProviderEntry::of(target).is_some_and(|entry| entry.subscription)
        && caller == ProviderActivationCaller::ProviderCommand
    {
        if let Err(failure) = run_provider_login(target, &hooks.run_provider_login) {
            let _ = write_provider_login_failure(deps, target, caller, failure);
            return Ok(false);
        }
        performed_login = Some(target);
        prepared_credential = match block_on(hooks.credential_resolver.prepare_credential(
            target,
            preferred_source,
            now,
            hooks.cancel,
        )) {
            Ok(credential) => credential,
            Err(error) => return Err(ActivateProviderSelectionError::Preparation(error)),
        };
    }

    if hooks.auth_mode != AuthMode::HostManaged && prepared_credential.is_none() {
        let detail = match target {
            ProviderId::Codex => "Codex credential is unavailable",
            ProviderId::Grok => "Grok credential is unavailable",
            ProviderId::Gateway => "configure a Gateway credential first",
            ProviderId::Configured(_) => "configured provider credential is unavailable",
        };
        let _ = write_provider_activation_error(deps, caller, detail);
        return Ok(false);
    }

    let Some(catalog_source) = (hooks.catalog_for_provider)(target) else {
        let detail = match target {
            ProviderId::Codex => "Codex model catalog is unavailable",
            ProviderId::Grok => "Grok model catalog is unavailable",
            ProviderId::Gateway => "Gateway model catalog is unavailable",
            ProviderId::Configured(_) => "configured provider model catalog is unavailable",
        };
        let _ = write_provider_activation_error(deps, caller, detail);
        return Ok(false);
    };

    let access = if hooks.auth_mode == AuthMode::HostManaged {
        trogonai_harness_auth::CatalogAccess::HostManaged
    } else {
        catalog_access_at(prepared_credential.as_ref(), now).with_explicit_authority()
    };
    let request = CatalogRequest {
        access,
        endpoint: hooks.models_path,
        view: CatalogView::Picker,
    };
    let loaded = match block_on(CatalogLoader::new(catalog_source.as_ref()).load(&request)) {
        CatalogOutcome::Loaded { catalog, provenance }
            if provenance.access.level == AccessLevel::Authenticated && !provenance.anonymous_fallback_used =>
        {
            catalog
        }
        CatalogOutcome::Failed(failed) => {
            let detail = format!(
                "could not load the target model catalog ({})",
                failed.failure.category.label()
            );
            let _ = write_provider_activation_error(deps, caller, &detail);
            return Ok(false);
        }
        CatalogOutcome::Loaded { .. } => {
            let _ = write_provider_activation_error(
                deps,
                caller,
                "target credential did not produce an authenticated model catalog",
            );
            return Ok(false);
        }
    };

    let saved_model = settings.active_model().map(|model| model.as_str());
    let Some(selected_model) = select_catalog_model(&loaded, saved_model) else {
        let _ = write_provider_activation_error(deps, caller, "target model catalog is empty");
        return Ok(false);
    };

    let patch = UserSettingsPatch {
        provider: Some(target),
        model_preference: Some(
            ModelPreferencePatch::new(target, selected_model)
                .map_err(|error| ActivateProviderSelectionError::Other(error.to_string()))?,
        ),
        credential_source: exact_source.map_or(CredentialSourcePatch::Unchanged, |source| {
            CredentialSourcePatch::Set(source)
        }),
        ..UserSettingsPatch::default()
    };
    if !(hooks.attempt_user_preferences)(patch) {
        let _ = write_provider_activation_error(deps, caller, "failed to save provider selection");
        return Ok(false);
    }

    if let Some(provider) = performed_login {
        let _ = write_stdout(
            deps,
            match provider {
                ProviderId::Codex => "Signed in with Codex.\n",
                ProviderId::Grok => "Signed in with Grok.\n",
                ProviderId::Gateway => unreachable!("gateway login is not reported here"),
                ProviderId::Configured(_) => "Configured provider credential is ready.\n",
            },
        );
    }
    if caller == ProviderActivationCaller::ProviderCommand {
        let message = match target {
            ProviderId::Gateway => "Provider set to Gateway.\n".to_owned(),
            ProviderId::Codex => "Provider set to Codex.\n".to_owned(),
            ProviderId::Grok => "Provider set to Grok.\n".to_owned(),
            ProviderId::Configured(_) => format!("Provider set to {}.\n", target.label()),
        };
        let _ = write_stdout(deps, &message);
    }
    Ok(true)
}

const fn preparation_failure_from_preparation(error: CredentialPreparationError) -> Option<PreparationFailure> {
    match error {
        CredentialPreparationError::StorageUnavailable => Some(PreparationFailure::CredentialStorageUnavailable),
        CredentialPreparationError::TemporarilyUnavailable => {
            Some(PreparationFailure::CredentialTemporarilyUnavailable)
        }
        CredentialPreparationError::PersistenceUncertain => {
            Some(PreparationFailure::CredentialRefreshPersistenceUncertain)
        }
        CredentialPreparationError::AuthorityChanged => Some(PreparationFailure::CredentialAuthorityChanged),
    }
}

/// Hooks the activation body reads off [`super::parse::Config`].
pub(crate) struct ProviderActivationHooks<'cfg> {
    pub auth_mode: AuthMode,
    pub models_path: &'cfg str,
    pub credential_resolver: &'cfg CredentialResolver<'cfg>,
    pub secret_store: &'cfg dyn SecretStore,
    pub clock: &'cfg dyn Clock,
    pub cancel: &'cfg CancelToken,
    pub load_merged_settings: LoadMergedSettingsFn,
    pub attempt_user_preferences: AttemptUserPreferencesFn,
    pub catalog_for_provider: CatalogForProviderFn,
    pub run_provider_login: RunProviderLoginFn,
    pub list_configured_models: ListConfiguredModelsFn,
}

pub(crate) type LoadMergedSettingsFn = Rc<dyn Fn() -> Result<Settings, String>>;
pub(crate) type AttemptUserPreferencesFn = Rc<dyn Fn(UserSettingsPatch) -> bool>;
pub(crate) type CatalogForProviderFn = Rc<dyn Fn(ProviderId) -> Option<Arc<dyn CatalogSource>>>;
pub(crate) type RunProviderLoginFn = Rc<dyn Fn(ProviderId) -> Result<(), ProviderLoginFailure>>;
/// Asks a configured provider what it serves, under the settings' registry.
pub(crate) type ListConfiguredModelsFn =
    Rc<dyn Fn(ProviderId, &trogonai_harness_config::Registry) -> ConfiguredListing>;

/// What a configured provider said about the models it serves.
#[derive(Debug)]
pub(crate) enum ConfiguredListing {
    /// The provider was not asked.
    Unavailable(UnlistedReason),
    /// The provider answered with these models, declared ones included.
    Listed(Vec<CatalogEntry>),
    /// The provider was asked and the listing could not be had.
    Failed(CatalogFailureError),
}

/// Why a configured provider was not asked what it serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnlistedReason {
    /// Its protocol or definition has no listing to ask.
    NoListing,
    /// It needs a key and none is set yet.
    NoCredential,
}

/// Checks a model named on the command against the provider's listing.
///
/// Only a listing that answered can refuse the model. A provider that cannot
/// be asked, or could not be reached, keeps the person's choice with a
/// warning: a key may be set after the provider is selected, and a network
/// failure says nothing about the model.
fn named_model_is_served(
    deps: &RunDeps,
    hooks: &ProviderActivationHooks<'_>,
    caller: ProviderActivationCaller,
    target: ProviderId,
    id: &str,
    registry: &trogonai_harness_config::Registry,
    named: &str,
) -> bool {
    let unchecked = |why: &str| {
        let _ = write_provider_activation_error(
            deps,
            caller,
            &format!("could not check {named} against the models {id} serves ({why}); saved unchecked"),
        );
        true
    };
    match (hooks.list_configured_models)(target, registry) {
        ConfiguredListing::Listed(entries) => {
            if entries.iter().any(|entry| entry.id.as_str() == named) {
                return true;
            }
            let _ = write_provider_activation_error(
                deps,
                caller,
                &format!("{named} is not a model {id} serves; `trogonai-agent models` lists them"),
            );
            false
        }
        ConfiguredListing::Unavailable(UnlistedReason::NoListing) => unchecked("it has no model listing"),
        ConfiguredListing::Unavailable(UnlistedReason::NoCredential) => unchecked("no key yet"),
        ConfiguredListing::Failed(failure) => unchecked(super::support::catalog_failure_detail(&failure)),
    }
}

/// Which surface reported a provider activation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderActivationCaller {
    /// `trogonai-agent provider …`
    ProviderCommand,
    /// A sign-in flow that also selects the route afterwards.
    ProviderLogin,
}

impl ProviderActivationCaller {
    const fn command_prefix(self) -> &'static str {
        match self {
            Self::ProviderCommand => "trogonai-agent provider",
            Self::ProviderLogin => "trogonai-agent login",
        }
    }
}

/// Writes one provider activation failure line to stderr.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_provider_activation_error(
    deps: &RunDeps,
    caller: ProviderActivationCaller,
    detail: &str,
) -> io::Result<()> {
    write_stderr(deps, &format!("{}: {detail}\n", caller.command_prefix()))
}

/// Tells a person authentication is host-managed.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_host_managed_auth_result(deps: &RunDeps) -> io::Result<()> {
    write_stdout(deps, HOST_MANAGED_AUTH_MESSAGE)?;
    write_stdout(deps, "\n")
}

/// What went wrong during an interactive provider sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderLoginFailure {
    /// Configured providers authenticate through settings rather than OAuth login.
    ConfiguredProviderUsesEnvironmentAuth,
    /// `error.ClientIdMissing`
    ClientIdMissing,
    /// `error.AccessDenied`, `error.ChatGptAuthorizationFailed`,
    /// `error.GrokAuthorizationFailed`
    AuthorizationDenied,
    /// `error.ExpiredToken` and the login timeout family.
    AuthorizationExpired,
    /// Any other sign-in fault.
    Failed,
    /// A typed credential error the activation path may surface.
    Credential(CredentialError),
}

impl ProviderLoginFailure {
    /// Maps an OAuth fault from a provider login attempt.
    #[must_use]
    pub const fn from_oauth(error: &OAuthError) -> Self {
        match error {
            OAuthError::AccessDenied => Self::AuthorizationDenied,
            OAuthError::ExpiredToken => Self::AuthorizationExpired,
            _ => Self::Failed,
        }
    }
}

/// The detail line for a preparation failure, secret-free.
#[must_use]
pub(crate) fn preparation_failure_text(provider: ProviderId, reason: PreparationFailure) -> String {
    let label = provider_catalog::label(&provider);
    match preparation_failure_notice(reason) {
        Some(notice) => format!("{label}: {notice}"),
        None => format!("{label} requires a new sign-in."),
    }
}

/// The four preparation errors activation surfaces treat as recoverable notices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum PreparationFailure {
    CredentialStorageUnavailable,
    CredentialTemporarilyUnavailable,
    CredentialRefreshPersistenceUncertain,
    CredentialAuthorityChanged,
}

/// Maps a classified credential failure to a preparation error, when one exists.
#[must_use]
pub(crate) const fn preparation_failure_from_reason(reason: CredentialFailureReason) -> Option<PreparationFailure> {
    match reason {
        CredentialFailureReason::InvalidCredential => None,
        CredentialFailureReason::InvalidStorage => Some(PreparationFailure::CredentialStorageUnavailable),
        CredentialFailureReason::TemporaryUnavailable => Some(PreparationFailure::CredentialTemporarilyUnavailable),
        CredentialFailureReason::PersistenceUncertain => {
            Some(PreparationFailure::CredentialRefreshPersistenceUncertain)
        }
        CredentialFailureReason::AuthorityChanged => Some(PreparationFailure::CredentialAuthorityChanged),
    }
}

const fn preparation_failure_notice(reason: PreparationFailure) -> Option<&'static str> {
    match reason {
        PreparationFailure::CredentialStorageUnavailable => {
            Some("Saved credential storage is unavailable. Check the saved credential, then retry.")
        }
        PreparationFailure::CredentialTemporarilyUnavailable => {
            Some("Credential refresh is temporarily unavailable. Retry shortly.")
        }
        PreparationFailure::CredentialRefreshPersistenceUncertain => {
            Some("Credential could not be saved. Check authentication storage before signing in again.")
        }
        PreparationFailure::CredentialAuthorityChanged => {
            Some("The credential account or team changed. Review authentication before retrying.")
        }
    }
}

/// Writes what a provider sign-in failure should tell a person.
///
/// # Errors
///
/// Returns whatever the underlying write failed with.
pub(crate) fn write_provider_login_failure(
    deps: &RunDeps,
    provider: ProviderId,
    caller: ProviderActivationCaller,
    failure: ProviderLoginFailure,
) -> io::Result<()> {
    let login_source = ProviderEntry::of(provider)
        .map(|entry| entry.login_source)
        .unwrap_or(CredentialSource::Configured);
    if let ProviderLoginFailure::Credential(ref error) = failure {
        let classified = classify_credential_failure(login_source, error);
        if matches!(
            classified.reason(),
            CredentialFailureReason::InvalidStorage | CredentialFailureReason::PersistenceUncertain
        ) && let Some(preparation) = preparation_failure_from_reason(classified.reason())
        {
            return write_provider_activation_error(deps, caller, &preparation_failure_text(provider, preparation));
        }
    }

    let detail = match failure {
        ProviderLoginFailure::ConfiguredProviderUsesEnvironmentAuth => {
            "configured providers authenticate through settings; use profile or environment configuration instead of trogonai-agent login"
        }
        ProviderLoginFailure::ClientIdMissing => {
            "missing TROGONAI_AGENT_OAUTH_CLIENT_ID; configure the trogonai Vercel App client id first"
        }
        ProviderLoginFailure::AuthorizationDenied => "authorization denied",
        ProviderLoginFailure::AuthorizationExpired => "authorization expired; run trogonai-agent login again",
        ProviderLoginFailure::Failed | ProviderLoginFailure::Credential(_) => "failed to sign in",
    };
    write_provider_activation_error(deps, caller, detail)
}

#[cfg(test)]
mod tests;
