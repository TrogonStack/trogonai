//! Production composition for `trogonai-agent login`, `trogonai-agent logout`, and `trogonai-agent teams`.

mod constants;

use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_auth::credentials::LoadMode;
use trogonai_harness_auth::provider_catalog::ProviderEntry;
use trogonai_harness_auth::{
    AuthMode, BrowserRequest, CredentialResolver, DeleteOutcome, GrantError, PollError, PollSeams, PrepareError,
    SignIn, SignInError, TeamChangeError, TeamsError, browser_open_is_offered, grok_logout,
};
use trogonai_harness_config::OpenMode;
use trogonai_harness_config::loader::SettingsLoader;
use trogonai_harness_config::settings_patch::{CredentialSourcePatch, UserSettingsPatch};
use trogonai_harness_config::settings_store::{CommitAttempt, Store, StoreHost};
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogFailureError, CatalogRequest, CatalogSource};
use trogonai_harness_gateway::{CodexModelCatalog, GatewayProvider, GrokModelCatalog};
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
use trogonai_harness_host::{CancelToken, Clock, Environment, HttpTransport, ProcessSpawn, SecretStore, Tracer};
use trogonai_harness_host_native::NativeTerminalInput;
use trogonai_harness_host_native::terminal_mode::NativeTerminalMode;
use trogonai_harness_types::Profile;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::time::UnixMillis;

use super::{EntryDeps, MODELS_PATH, Machine, ProfileSeams};
use crate::surface::parse::{RunDeps, RunResult};
use crate::surface::provider_activation::{
    AttemptUserPreferencesFn, CatalogForProviderFn, CliTeamValidationContext, ConfiguredListing,
    ListConfiguredModelsFn, LoadMergedSettingsFn, ProviderActivationCaller, ProviderActivationHooks,
    ProviderLoginFailure, RunProviderLoginFn, UnlistedReason, ValidateAndSelectTeamError, activate_provider_selection,
    validate_and_select_team, write_host_managed_auth_result, write_provider_login_failure,
};
use crate::surface::run::{
    ArmOutcome, DialogueSeam, SignInAbort, SignInFinish, TeamRowError, run_logout as dialogue_logout, run_sign_in,
    setup_terminal_available_default, team_row, write_real_stderr, write_real_stdout,
};
use crate::surface::run::{write_stderr, write_stdout};
use constants::{AUTH_MODE_VARIABLE, GATEWAY_CATALOG_REFRESH};

/// A [`RunDeps`] whose write seams reach the real terminal and whose other
/// fields are unreachable stubs, for provider activation dispatch.
pub(super) fn activation_run_deps(process: Arc<dyn ProcessSpawn>) -> RunDeps {
    RunDeps {
        process,
        write_stdout: Rc::new(write_real_stdout),
        write_stderr: Rc::new(write_real_stderr),
        load_startup_state: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        load_catalog_startup_state: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        load_startup_state_without_credentials: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        load_startup_status: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        getenv: Rc::new(|_| unreachable!("not exercised by provider auth")),
        read_masked_key: Rc::new(|_| unreachable!("not exercised by provider auth")),
        setup_terminal_available: Rc::new(setup_terminal_available_default),
        run_login: Rc::new(|_| unreachable!("not exercised by provider auth")),
        run_logout: Rc::new(|_| unreachable!("not exercised by provider auth")),
        run_teams: Rc::new(|| unreachable!("not exercised by provider auth")),
        run_provider: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        run_acp_server: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        execute_workspace_command: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        collect_doctor: Rc::new(|_, _, _| unreachable!("not exercised by provider auth")),
        lint_guidance: Rc::new(|_| unreachable!("not exercised by this test")),
        usage_host: Rc::new(|_| unreachable!("not exercised by provider auth")),
        set_user_preferences: Rc::new(|_| unreachable!("not exercised by provider auth")),
        run_upgrade: Rc::new(|_| unreachable!("not exercised by provider auth")),
        run_replay: Rc::new(|_| unreachable!("not exercised by provider auth")),
        realpath_cwd: Rc::new(|| unreachable!("not exercised by provider auth")),
        load_latest_session_summary: Rc::new(|_| unreachable!("not exercised by provider auth")),
        load_session_detail: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        recover_session: Rc::new(|_, _| unreachable!("not exercised by provider auth")),
        migrate_session: Rc::new(|_, _, _| unreachable!("not exercised by provider auth")),
        list_sessions_page: Rc::new(|_, _, _, _| unreachable!("not exercised by provider auth")),
        run_ask: Rc::new(|_, _, _, _| unreachable!("not exercised by provider auth")),
    }
}

/// Dispatches `trogonai-agent login` with provider activation.
pub fn run_login(entry: Rc<EntryDeps>, deps: &RunDeps, provider: Option<ProviderId>) -> RunResult {
    let auth_mode = auth_mode_from_environment(entry.machine().environment.as_ref());
    if auth_mode == AuthMode::HostManaged {
        if write_host_managed_auth_result(deps).is_err() {
            return RunResult::HandledFailure;
        }
        return RunResult::HandledSuccess;
    }

    let login_provider = provider.unwrap_or(ProviderId::Gateway);
    let cancel = CancelToken::new();
    let resolver = entry.profile().resolver(entry.machine());
    let secret_store = entry.profile().profile_secret_store();
    let hooks = build_hooks(
        Rc::clone(&entry),
        &cancel,
        auth_mode,
        &resolver,
        secret_store.as_ref(),
        entry.machine().clock.as_ref(),
    );

    if let Err(failure) = (hooks.run_provider_login)(login_provider) {
        let _ = write_provider_login_failure(deps, login_provider, ProviderActivationCaller::ProviderLogin, failure);
        return RunResult::HandledFailure;
    }

    let exact_source = if login_provider == ProviderId::Gateway {
        Some(CredentialSource::TrogonaiLogin)
    } else {
        None
    };
    if !activate_provider_selection(
        deps,
        &hooks,
        login_provider,
        ProviderActivationCaller::ProviderLogin,
        exact_source,
        None,
    ) {
        return RunResult::HandledFailure;
    }

    let message = match login_provider {
        ProviderId::Gateway => {
            "Signed in to Vercel.\nAI Gateway access may still require billing or API setup for the selected account.\n"
        }
        ProviderId::Codex => "Signed in with Codex.\n",
        ProviderId::Grok => "Signed in with Grok.\n",
        ProviderId::Configured(_) => "Configured provider selected.\n",
    };
    if write_stdout(deps, message).is_err() {
        return RunResult::HandledFailure;
    }
    RunResult::HandledSuccess
}

/// Dispatches `trogonai-agent logout` for one provider route.
pub(super) fn run_logout(entry: Rc<EntryDeps>, deps: &RunDeps, provider: Option<ProviderId>) -> RunResult {
    let auth_mode = auth_mode_from_environment(entry.machine().environment.as_ref());
    if auth_mode == AuthMode::HostManaged {
        if write_host_managed_auth_result(deps).is_err() {
            return RunResult::HandledFailure;
        }
        return RunResult::HandledSuccess;
    }

    let logout_provider = provider.unwrap_or(ProviderId::Gateway);
    match logout_provider {
        ProviderId::Codex => run_codex_logout(&entry, deps),
        ProviderId::Grok => run_grok_logout(&entry, deps),
        ProviderId::Gateway => run_gateway_logout(entry, deps),
        ProviderId::Configured(_) => RunResult::HandledSuccess,
    }
}

/// Dispatches `trogonai-agent provider` by activating the requested route.
pub(super) fn run_provider(entry: Rc<EntryDeps>, deps: &RunDeps, target: ProviderId, model: Option<&str>) -> RunResult {
    let cancel = CancelToken::new();
    let resolver = entry.profile().resolver(entry.machine());
    let secret_store = entry.profile().profile_secret_store();
    let hooks = build_hooks(
        Rc::clone(&entry),
        &cancel,
        auth_mode_from_environment(entry.machine().environment.as_ref()),
        &resolver,
        secret_store.as_ref(),
        entry.machine().clock.as_ref(),
    );

    if activate_provider_selection(
        deps,
        &hooks,
        target,
        ProviderActivationCaller::ProviderCommand,
        None,
        model,
    ) {
        RunResult::HandledSuccess
    } else {
        RunResult::HandledFailure
    }
}

/// Dispatches `trogonai-agent teams` with catalog validation and provider activation.
pub(super) fn run_teams(entry: Rc<EntryDeps>, deps: &RunDeps) -> RunResult {
    let auth_mode = auth_mode_from_environment(entry.machine().environment.as_ref());
    if auth_mode == AuthMode::HostManaged {
        if write_host_managed_auth_result(deps).is_err() {
            return RunResult::HandledFailure;
        }
        return RunResult::HandledSuccess;
    }

    let cancel = CancelToken::new();
    let resolver = entry.profile().resolver(entry.machine());
    let mut dialogue = ActivationDialogue { deps };

    let selection = match block_on(resolver.team_selection(&cancel)) {
        Ok(selection) => selection,
        Err(error) => {
            let _ = write_stderr(deps, &teams_error_message(&error));
            return RunResult::HandledFailure;
        }
    };

    let index = match team_row(
        &mut dialogue,
        &selection,
        &NativeTerminalMode::new(),
        &NativeTerminalInput::new(),
    ) {
        Ok(Some(index)) => index,
        Ok(None) => {
            let _ = write_stderr(deps, "trogonai-agent teams: failed to switch team\n");
            return RunResult::HandledFailure;
        }
        Err(TeamRowError::InvalidSelection) => {
            let _ = write_stderr(deps, "trogonai-agent teams: no team selected\n");
            return RunResult::HandledFailure;
        }
        Err(TeamRowError::Io(error)) => {
            let _ = write_stderr(deps, &format!("trogonai-agent teams: {error}\n"));
            return RunResult::HandledFailure;
        }
    };

    let team = &selection.teams()[index];
    let name = team.name().to_owned();
    let slug = team.slug().to_owned();
    let now = UnixMillis::from_system_time(entry.machine().clock.now()).unwrap_or(UnixMillis::new(0));
    let catalog = GatewayCatalog(Arc::new(GatewayProvider::new(
        entry.profile().http(),
        ResolvedCredential::unresolved(),
    )));
    let validation = CliTeamValidationContext::new(&catalog, MODELS_PATH);
    if let Err(error) = block_on(validate_and_select_team(
        &selection,
        index,
        &validation,
        entry.profile().sessions(),
        &cancel,
        now,
    )) {
        let _ = write_stderr(deps, &validate_team_error_message(&error));
        return RunResult::HandledFailure;
    }

    let secret_store = entry.profile().profile_secret_store();
    let hooks = build_hooks(
        Rc::clone(&entry),
        &cancel,
        auth_mode,
        &resolver,
        secret_store.as_ref(),
        entry.machine().clock.as_ref(),
    );
    if !activate_provider_selection(
        deps,
        &hooks,
        ProviderId::Gateway,
        ProviderActivationCaller::ProviderLogin,
        Some(CredentialSource::TrogonaiLogin),
        None,
    ) {
        return RunResult::HandledFailure;
    }

    let _ = write_stdout(deps, &format!("Selected Vercel team: {name} ({slug}).\n"));
    RunResult::HandledSuccess
}

fn auth_mode_from_environment(environment: &dyn Environment) -> AuthMode {
    AuthMode::parse(environment.var(AUTH_MODE_VARIABLE).as_deref()).unwrap_or(AuthMode::Local)
}

fn build_hooks<'cfg>(
    entry: Rc<EntryDeps>,
    cancel: &'cfg CancelToken,
    auth_mode: AuthMode,
    credential_resolver: &'cfg CredentialResolver<'cfg>,
    secret_store: &'cfg dyn SecretStore,
    clock: &'cfg dyn Clock,
) -> ProviderActivationHooks<'cfg> {
    let catalog_for_provider =
        CatalogSources::new(entry.machine(), entry.profile(), cancel).into_catalog_for_provider();
    ProviderActivationHooks {
        auth_mode,
        models_path: MODELS_PATH,
        credential_resolver,
        secret_store,
        clock,
        cancel,
        load_merged_settings: load_merged_settings_fn(Rc::clone(&entry)),
        attempt_user_preferences: attempt_user_preferences_fn(Rc::clone(&entry)),
        catalog_for_provider,
        run_provider_login: run_provider_login_fn(Rc::clone(&entry)),
        list_configured_models: list_configured_models_fn(Rc::clone(&entry), cancel.clone()),
    }
}

/// Asks a configured provider what it serves, with its own key, the way
/// `trogonai-agent models` does.
fn list_configured_models_fn(entry: Rc<EntryDeps>, cancel: CancelToken) -> ListConfiguredModelsFn {
    Rc::new(move |provider, registry| {
        let Some(bundle) = trogonai_harness_agent::configured_route::bundle(provider, registry) else {
            return ConfiguredListing::Unavailable(UnlistedReason::NoListing);
        };
        if !bundle.lists_models() {
            return ConfiguredListing::Unavailable(UnlistedReason::NoListing);
        }
        let machine = entry.machine();
        let key = if bundle.spec().auth == trogonai_harness_gateway::ConfiguredAuth::None {
            None
        } else {
            let resolution = block_on(entry.profile().resolver(machine).resolve_for_provider(
                LoadMode::Stored,
                provider,
                None,
                &cancel,
            ));
            match resolution.credential {
                Some(credential) if !credential.token.expose().is_empty() => Some(credential.token),
                _ => return ConfiguredListing::Unavailable(UnlistedReason::NoCredential),
            }
        };
        let timing = trogonai_harness_gateway::ConfiguredStreamTiming::new(
            Arc::clone(&machine.clock),
            Arc::clone(&machine.timer),
        );
        match block_on(bundle.live_catalog(
            &entry.profile().http(),
            &timing,
            key.as_ref().map(trogonai_harness_types::Credential::expose),
            &cancel,
        )) {
            Ok(entries) => ConfiguredListing::Listed(entries),
            Err(failure) => ConfiguredListing::Failed(failure),
        }
    })
}

fn load_merged_settings_fn(entry: Rc<EntryDeps>) -> LoadMergedSettingsFn {
    Rc::new(move || {
        let machine = entry.machine();
        let paths = machine.config_paths().map_err(|error| error.to_string())?;
        let mut loader = SettingsLoader::new(&paths, machine.files.clone());
        match entry.profile().settings_store(machine) {
            Some(store) => {
                loader = loader.reading_profile(&store);
                block_on(loader.merged(machine.environment.as_ref())).map_err(|error| error.to_string())
            }
            None => block_on(loader.merged(machine.environment.as_ref())).map_err(|error| error.to_string()),
        }
    })
}

fn attempt_user_preferences_fn(entry: Rc<EntryDeps>) -> AttemptUserPreferencesFn {
    let selected_profile = entry.profile().selected_profile().clone();
    let profile_handle = Arc::clone(entry.profile().handle());
    Rc::new(move |patch| {
        let machine = entry.machine();
        let host = StoreHost::new(machine.clock.clone(), machine.timer.clone(), machine.entropy.clone());
        let mut store = match block_on(Store::from_profile(
            profile_handle.as_ref(),
            &selected_profile,
            OpenMode::Writable,
            host,
        )) {
            Ok(store) => store,
            Err(_) => return false,
        };
        matches!(block_on(store.attempt_user_patch(patch)), CommitAttempt::Answered(_))
    })
}

fn run_provider_login_fn(entry: Rc<EntryDeps>) -> RunProviderLoginFn {
    Rc::new(move |provider| match provider {
        ProviderId::Gateway => run_gateway_provider_login(entry.as_ref()),
        ProviderId::Codex | ProviderId::Grok => {
            super::subscription_login::run_subscription_login(entry.as_ref(), provider)
        }
        ProviderId::Configured(_) => {
            let _ = ProviderEntry::of(provider);
            Err(ProviderLoginFailure::ConfiguredProviderUsesEnvironmentAuth)
        }
    })
}

fn run_gateway_provider_login(entry: &EntryDeps) -> Result<(), ProviderLoginFailure> {
    let machine = entry.machine();
    let profile = entry.profile();
    let mut dialogue = StdioActivationDialogue;
    let cancel = CancelToken::new();
    let sign_in = SignIn::new(
        profile.sessions(),
        profile.transport(),
        machine.environment.as_ref(),
        machine.clock.as_ref(),
    );
    let browser_offered = browser_open_is_offered(false, setup_terminal_available_default(), true);
    let browser = NativeBrowserRequest;
    let opener = machine.url_opener();
    let seams = PollSeams {
        clock: machine.clock.as_ref(),
        timer: machine.timer.as_ref(),
        cancel: &cancel,
        browser: &browser,
        opener: &opener,
    };
    match block_on(run_sign_in(
        &mut dialogue,
        &sign_in,
        &cancel,
        browser_offered,
        &seams,
        &NativeTerminalMode::new(),
        &NativeTerminalInput::new(),
    )) {
        Ok(SignInFinish::Saved) => Ok(()),
        Ok(SignInFinish::Aborted(abort)) => Err(provider_login_failure_from_abort(&abort)),
        Err(_) => Err(ProviderLoginFailure::Failed),
    }
}

fn provider_login_failure_from_abort(abort: &SignInAbort) -> ProviderLoginFailure {
    match abort {
        SignInAbort::Prepare(PrepareError::OAuth(oauth))
        | SignInAbort::Wait(SignInError::Grant(GrantError::OAuth(oauth)))
        | SignInAbort::Wait(SignInError::Poll(PollError::OAuth(oauth))) => ProviderLoginFailure::from_oauth(oauth),
        SignInAbort::Wait(SignInError::Poll(PollError::TimedOut)) => ProviderLoginFailure::AuthorizationExpired,
        SignInAbort::Prepare(PrepareError::Issuer(_))
        | SignInAbort::Wait(_)
        | SignInAbort::InvalidTeamSelection
        | SignInAbort::TeamChange(_) => ProviderLoginFailure::Failed,
    }
}

fn run_gateway_logout(entry: Rc<EntryDeps>, deps: &RunDeps) -> RunResult {
    let cancel = CancelToken::new();
    let mut dialogue = ActivationDialogue { deps };
    let outcome = match block_on(dialogue_logout(
        &mut dialogue,
        entry.profile().sessions(),
        entry.profile().transport(),
        &cancel,
    )) {
        Ok(outcome) => outcome,
        Err(_) => {
            let _ = write_stderr(
                deps,
                "trogonai-agent logout: failed to durably remove saved trogonai-agent login\n",
            );
            return RunResult::HandledFailure;
        }
    };

    if outcome == ArmOutcome::HandledSuccess {
        let patch = UserSettingsPatch {
            credential_source: CredentialSourcePatch::Clear,
            ..UserSettingsPatch::default()
        };
        if !attempt_user_preferences_fn(Rc::clone(&entry))(patch) {
            let _ = write_stderr(
                deps,
                "trogonai-agent logout: signed out, but failed to clear the saved trogonai-agent login selection\n",
            );
            return RunResult::HandledFailure;
        }
    }

    match outcome {
        ArmOutcome::HandledSuccess => RunResult::HandledSuccess,
        ArmOutcome::HandledFailure => RunResult::HandledFailure,
    }
}

fn run_codex_logout(entry: &EntryDeps, deps: &RunDeps) -> RunResult {
    subscription_logout(
        entry,
        deps,
        Profile::CHATGPT_AUTH_FILE,
        "chatgpt-auth.lock",
        "ChatGPT",
        "Signed out of Codex.\n",
        "No Codex login session found.\n",
        "trogonai-agent logout: failed to durably remove saved Codex login\n",
    )
}

fn run_grok_logout(entry: &EntryDeps, deps: &RunDeps) -> RunResult {
    let cancel = CancelToken::new();
    let store = entry
        .profile()
        .sessions()
        .subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok");
    let machine = entry.machine();
    let outcome = match block_on(grok_logout(
        &store,
        entry.profile().transport(),
        machine.environment.as_ref(),
        &cancel,
    )) {
        Ok(outcome) => outcome,
        Err(_) => {
            let _ = write_stderr(
                deps,
                "trogonai-agent logout: failed to durably remove saved Grok login\n",
            );
            return RunResult::HandledFailure;
        }
    };
    if outcome.revocation_failed {
        let _ = write_stderr(
            deps,
            "trogonai-agent logout: local Grok session removed, but remote revocation could not be confirmed\n",
        );
    }
    match outcome.deletion {
        DeleteOutcome::Deleted => {
            let _ = write_stdout(deps, "Signed out of Grok.\n");
            RunResult::HandledSuccess
        }
        DeleteOutcome::Missing => {
            let _ = write_stdout(deps, "No Grok login session found.\n");
            RunResult::HandledSuccess
        }
        DeleteOutcome::DeletedNotDurable => {
            let _ = write_stderr(
                deps,
                "trogonai-agent logout: failed to durably remove saved Grok login\n",
            );
            RunResult::HandledFailure
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn subscription_logout(
    entry: &EntryDeps,
    deps: &RunDeps,
    auth_file: &'static str,
    lock_file: &'static str,
    label: &'static str,
    deleted_message: &str,
    missing_message: &str,
    failure_message: &str,
) -> RunResult {
    let cancel = CancelToken::new();
    let store = entry
        .profile()
        .sessions()
        .subscription_store(auth_file, lock_file, label);
    let outcome = match block_on(store.begin_existing(&cancel)) {
        Ok(Some(mutation)) => block_on(mutation.delete()).unwrap_or(DeleteOutcome::DeletedNotDurable),
        Ok(None) => DeleteOutcome::Missing,
        Err(_) => {
            let _ = write_stderr(deps, failure_message);
            return RunResult::HandledFailure;
        }
    };
    match outcome {
        DeleteOutcome::Deleted => {
            let _ = write_stdout(deps, deleted_message);
            RunResult::HandledSuccess
        }
        DeleteOutcome::Missing => {
            let _ = write_stdout(deps, missing_message);
            RunResult::HandledSuccess
        }
        DeleteOutcome::DeletedNotDurable => {
            let _ = write_stderr(deps, failure_message);
            RunResult::HandledFailure
        }
    }
}

struct CatalogSources {
    http: Arc<dyn HttpTransport>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
    clock: Arc<dyn Clock>,
    store: trogonai_harness_host::PrivateStore,
    cancel: CancelToken,
    gateway: Arc<GatewayProvider<Arc<dyn HttpTransport>>>,
}

impl CatalogSources {
    pub fn new(machine: &Machine, profile: &ProfileSeams, cancel: &CancelToken) -> Self {
        let http = profile.http();
        Self {
            http: http.clone(),
            timer: machine.timer.clone(),
            clock: machine.clock.clone(),
            store: profile.store().clone(),
            cancel: cancel.clone(),
            gateway: Arc::new(GatewayProvider::new(http, ResolvedCredential::unresolved())),
        }
    }

    fn into_catalog_for_provider(self) -> CatalogForProviderFn {
        let http = self.http;
        let timer = self.timer;
        let clock = self.clock;
        let store = self.store;
        let cancel = self.cancel;
        let gateway = self.gateway;
        Rc::new(move |provider| match provider {
            ProviderId::Gateway => Some(Arc::new(GatewayCatalog(gateway.clone())) as Arc<dyn CatalogSource>),
            ProviderId::Codex => Some(Arc::new(CodexCatalogSource {
                http: Arc::clone(&http),
                timer: Arc::clone(&timer),
                clock: Arc::clone(&clock),
                store: store.clone(),
                cancel: cancel.clone(),
            }) as Arc<dyn CatalogSource>),
            ProviderId::Grok => Some(Arc::new(GrokCatalogSource {
                http: Arc::clone(&http),
                timer: Arc::clone(&timer),
                clock: Arc::clone(&clock),
                store: store.clone(),
                cancel: cancel.clone(),
            }) as Arc<dyn CatalogSource>),
            ProviderId::Configured(_) => None,
        })
    }
}

struct GatewayCatalog(Arc<GatewayProvider<Arc<dyn HttpTransport>>>);

#[async_trait]
impl CatalogSource for GatewayCatalog {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        self.0.fetch(request).await
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(GATEWAY_CATALOG_REFRESH)
    }
}

struct CodexCatalogSource {
    http: Arc<dyn HttpTransport>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
    clock: Arc<dyn Clock>,
    store: trogonai_harness_host::PrivateStore,
    cancel: CancelToken,
}

#[async_trait]
impl CatalogSource for CodexCatalogSource {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let tracer = Tracer::disabled();
        let catalog = CodexModelCatalog::new(
            &self.http,
            self.timer.as_ref(),
            &self.cancel,
            Some(&self.store),
            now.as_millis(),
            &tracer,
        );
        catalog.fetch(request).await
    }
}

struct GrokCatalogSource {
    http: Arc<dyn HttpTransport>,
    timer: Arc<dyn trogonai_harness_host::Timer>,
    clock: Arc<dyn Clock>,
    store: trogonai_harness_host::PrivateStore,
    cancel: CancelToken,
}

#[async_trait]
impl CatalogSource for GrokCatalogSource {
    async fn fetch(&self, request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailureError> {
        let now = UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0));
        let tracer = Tracer::disabled();
        let catalog = GrokModelCatalog::new(
            &self.http,
            self.timer.as_ref(),
            &self.cancel,
            Some(&self.store),
            now.as_millis(),
            &tracer,
        );
        catalog.fetch(request).await
    }
}

struct ActivationDialogue<'a> {
    deps: &'a RunDeps,
}

impl DialogueSeam for ActivationDialogue<'_> {
    fn write_stdout(&mut self, text: &str) -> io::Result<()> {
        write_stdout(self.deps, text)
    }

    fn write_stderr(&mut self, text: &str) -> io::Result<()> {
        write_stderr(self.deps, text)
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line.trim_end_matches(['\n', '\r']).to_owned())),
            Err(error) => Err(error),
        }
    }
}

struct StdioActivationDialogue;

impl DialogueSeam for StdioActivationDialogue {
    fn write_stdout(&mut self, text: &str) -> io::Result<()> {
        write_real_stdout(text)
    }

    fn write_stderr(&mut self, text: &str) -> io::Result<()> {
        write_real_stderr(text)
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line.trim_end_matches(['\n', '\r']).to_owned())),
            Err(error) => Err(error),
        }
    }
}

struct NativeBrowserRequest;

#[async_trait]
impl BrowserRequest for NativeBrowserRequest {
    async fn asked_within(&self, slice: Duration) -> bool {
        browser_requested_within(&NativeTerminalInput::new(), slice)
    }
}

fn browser_requested_within(input: &dyn TerminalInput, slice: Duration) -> bool {
    let Ok(poll) = input.poll_input(PollTimeout::Until(slice)) else {
        return false;
    };
    if !poll.is_readable() {
        return false;
    }
    let mut bytes = [0u8; 256];
    loop {
        let Ok(read) = input.read(&mut bytes) else {
            return false;
        };
        if read == 0 || bytes[..read].contains(&b'\n') {
            return true;
        }
    }
}

fn teams_error_message(error: &TeamsError) -> String {
    let message = match error {
        TeamsError::NoSession => "trogonai-agent teams: run trogonai-agent login first\n",
        TeamsError::Refused => "trogonai-agent teams: failed to list Vercel teams\n",
        TeamsError::Renewal(trogonai_harness_auth::CredentialError::OAuth(
            trogonai_harness_auth::OAuthError::AccessDenied,
        )) => "trogonai-agent teams: authorization denied\n",
        _ => "trogonai-agent teams: failed to switch team\n",
    };
    message.to_owned()
}

fn validate_team_error_message(error: &ValidateAndSelectTeamError) -> String {
    match error {
        ValidateAndSelectTeamError::ValidationFailed => {
            "trogonai-agent teams: selected team could not access AI Gateway\n".to_owned()
        }
        ValidateAndSelectTeamError::Change(change) => match change {
            TeamChangeError::SessionChanged => "trogonai-agent teams: authentication changed; try again\n".to_owned(),
            TeamChangeError::InvalidSelection => "trogonai-agent teams: no team selected\n".to_owned(),
            TeamChangeError::Store(_) => "trogonai-agent teams: failed to switch team\n".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests;
