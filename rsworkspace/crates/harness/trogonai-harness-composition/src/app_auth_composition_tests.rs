use trogonai_harness_auth::{AuthRuntime, PickerRuntime};
use trogonai_harness_host::Tracer;
use trogonai_harness_types::ProviderId;

use super::*;
use trogonai_harness_interaction::app_provider_runtime::Runtime as ProviderRuntime;

struct App {
    profile: RuntimeProfile,
    auth_mode: AuthMode,
    provider: ProviderRuntime,
    events: Vec<String>,
    preferred: Option<CredentialSource>,
    preparation_pending: bool,
    /// A background refresh result waiting to be polled, if any.
    pending_refresh_ready: Option<trogonai_harness_auth::SelectedCredential>,
    /// Sources passed to `adopt_prepared_credential`, in call order.
    adopted: Vec<CredentialSource>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            profile: RuntimeProfile::NATIVE,
            auth_mode: AuthMode::Local,
            provider: ProviderRuntime::new(),
            events: Vec::new(),
            preferred: None,
            preparation_pending: false,
            pending_refresh_ready: None,
            adopted: Vec::new(),
        }
    }
}

impl HasProviderSelection for App {
    fn provider_selection(&self) -> &ProviderRuntime {
        &self.provider
    }

    fn provider_selection_mut(&mut self) -> &mut ProviderRuntime {
        &mut self.provider
    }
}

#[async_trait::async_trait(?Send)]
impl AuthCompositionApplication for App {
    type Error = String;

    fn auth_mode(&self) -> AuthMode {
        self.auth_mode
    }

    fn runtime_profile(&self) -> RuntimeProfile {
        self.profile
    }

    async fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.events.push(format!("notice:{}:{}", notice.topic, notice.body));
        Ok(())
    }

    fn request_footer_render(&mut self) {
        self.events.push("footer".to_owned());
    }

    fn cancel_prompt_credential_refresh(&mut self, _: &mut AuthRuntime) {
        self.events.push("cancel-refresh".to_owned());
    }

    fn reset_model_cache_for_provider_change(&mut self) {
        self.events.push("reset-for-provider".to_owned());
    }

    fn reset_model_cache(&mut self) {
        self.events.push("reset-cache".to_owned());
    }

    fn credential_changed(&mut self, _: &AuthRuntime) {}

    async fn open_onboarding_picker(
        &mut self,
        _: &mut AuthRuntime,
        _: &mut PickerRuntime,
        _: &dyn CredentialDirectory,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn ensure_prompt_credential(
        &mut self,
        _: &mut AuthRuntime,
        _: &mut PickerRuntime,
        _: &dyn CredentialDirectory,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn prepare_prompt_credential(
        &mut self,
        _: &mut AuthRuntime,
        _: &mut PickerRuntime,
        _: &dyn CredentialDirectory,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn preferred_gateway_credential_source(&self) -> Result<Option<CredentialSource>, Self::Error> {
        Ok(self.preferred)
    }

    async fn begin_provider_picker_inventory_refresh(&mut self) -> Result<(), Self::Error> {
        self.events.push("provider-picker".to_owned());
        Ok(())
    }

    fn provider_preparation_pending(&self, _: &AuthRuntime) -> bool {
        self.preparation_pending
    }

    fn begin_prompt_credential_refresh(&mut self, _: &mut AuthRuntime) -> PromptCredentialRefreshStart {
        PromptCredentialRefreshStart::NotNeeded
    }

    fn poll_prompt_credential_refresh(&mut self, _: &mut AuthRuntime) -> PromptCredentialRefreshPoll {
        match self.pending_refresh_ready.take() {
            Some(credential) => PromptCredentialRefreshPoll::Ready(credential),
            None => PromptCredentialRefreshPoll::Idle,
        }
    }

    fn adopt_prepared_credential(
        &mut self,
        auth: &mut AuthRuntime,
        credential: trogonai_harness_auth::SelectedCredential,
    ) -> bool {
        self.adopted.push(credential.source);
        auth.adopt(credential)
    }

    async fn recover_prompt_credential_refresh_failure(
        &mut self,
        _: &mut AuthRuntime,
        _: &mut PickerRuntime,
        _: &dyn CredentialDirectory,
        _: CredentialSource,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    async fn select_provider_credential(
        &mut self,
        _: &mut AuthRuntime,
        _: ProviderId,
        _: Option<CredentialSource>,
        _: &dyn CredentialDirectory,
    ) -> Result<ProviderCredentialSelection, Self::Error> {
        Ok(ProviderCredentialSelection::Unchanged)
    }
}

struct NoDirectory;

#[async_trait::async_trait]
impl CredentialDirectory for NoDirectory {
    async fn source_exists(&self, _: CredentialSource) -> bool {
        false
    }

    async fn load_source(
        &self,
        _: CredentialSource,
        _: &trogonai_harness_host::CancelToken,
    ) -> Result<Option<trogonai_harness_auth::SelectedCredential>, trogonai_harness_auth::CredentialError> {
        Ok(None)
    }
}

#[test]
fn provider_command_is_unavailable_on_wasm_hosts() {
    futures_executor::block_on(async {
        let mut app = App {
            profile: RuntimeProfile::WASM,
            ..App::default()
        };
        Runtime::run_provider_command(&mut app)
            .await
            .expect("wasm provider command");
        assert!(app.events.iter().any(|event| event.contains("unavailable")));
    });
}

#[test]
fn restore_session_credential_resets_cache_when_provider_changes() {
    futures_executor::block_on(async {
        let mut app = App::default();
        app.provider.replace_selection(ProviderId::Codex, "codex-model");
        let mut auth = AuthRuntime::new();
        let mut picker = PickerRuntime::default();
        let directory = NoDirectory;
        Runtime::restore_session_credential(
            &mut app,
            &mut auth,
            &mut picker,
            &directory,
            &Tracer::disabled(),
            ProviderId::Gateway,
        )
        .await
        .expect("restore credential");
        assert!(app.events.contains(&"cancel-refresh".to_owned()));
        assert!(app.events.contains(&"reset-for-provider".to_owned()));
    });
}

/// A refresh started for the credential source selected when it began
/// must not overwrite a newer selection the person made while it was
/// still running: the resolved result names the source it was for, and a
/// mismatch against the source now selected means it is stale.
#[test]
fn a_stale_refresh_result_does_not_overwrite_a_newer_credential_selection() {
    futures_executor::block_on(async {
        let mut app = App::default();
        let mut auth = AuthRuntime::new();
        auth.adopt(trogonai_harness_auth::SelectedCredential {
            token: trogonai_harness_types::Credential::new("login-token").expect("valid token"),
            source: CredentialSource::TrogonaiLogin,
            account_id: None,
            team_id: None,
            team_slug: None,
            refresh_after: None,
        });

        // The refresh in flight was started for a source the person has
        // since moved away from: it resolves for ChatgptSubscription,
        // but TrogonaiLogin is what is selected by the time it reports Ready.
        app.pending_refresh_ready = Some(trogonai_harness_auth::SelectedCredential {
            token: trogonai_harness_types::Credential::new("stale-subscription-token").expect("valid token"),
            source: CredentialSource::ChatgptSubscription,
            account_id: None,
            team_id: None,
            team_slug: None,
            refresh_after: None,
        });

        let mut picker = PickerRuntime::default();
        let directory = NoDirectory;
        Runtime::collect_pending_prompt_credential(&mut app, &mut auth, &mut picker, &directory)
            .await
            .expect("collecting prompt credential");

        assert!(
            app.adopted.is_empty(),
            "a stale refresh result must never reach adopt_prepared_credential"
        );
        assert_eq!(
            auth.credential_source(),
            Some(CredentialSource::TrogonaiLogin),
            "the newer selection must survive an in-flight refresh resolved for a \
                 different source"
        );
    });
}

struct Slots(
    Vec<(
        &'static str,
        trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot,
    )>,
);

impl ConfiguredProviderCredentials for Slots {
    fn credential_slot(
        &self,
        label: &str,
    ) -> Option<trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot> {
        self.0
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, slot)| slot.clone())
    }
}

fn openrouter_reading_its_variable() -> Slots {
    Slots(vec![(
        "openrouter",
        trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot::Bearer {
            env_var: "OPENROUTER_API_KEY".to_owned(),
        },
    )])
}

fn openrouter() -> ProviderId {
    ProviderId::parse("openrouter").expect("a configured provider id")
}

#[test]
fn a_prompt_for_a_configured_provider_without_its_key_is_refused_naming_the_key() {
    let refusal = missing_prompt_credential_refusal(openrouter(), false, &openrouter_reading_its_variable())
        .expect("a prompt with no key for its configured provider is refused");

    assert_eq!(refusal.tone, NoticeTone::Warning);
    assert_eq!(
        refusal.body,
        "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
    );
}

#[test]
fn a_prompt_with_its_key_in_hand_is_not_refused() {
    assert!(missing_prompt_credential_refusal(openrouter(), true, &openrouter_reading_its_variable()).is_none());
}

#[test]
fn a_configured_provider_that_sends_no_key_is_not_refused() {
    let slots = Slots(vec![(
        "openrouter",
        trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot::None,
    )]);

    assert!(missing_prompt_credential_refusal(openrouter(), false, &slots).is_none());
}

#[test]
fn gateway_and_subscription_routes_keep_their_own_sign_in_flow() {
    for provider in [ProviderId::Gateway, ProviderId::Codex, ProviderId::Grok] {
        assert!(missing_prompt_credential_refusal(provider, false, &openrouter_reading_its_variable()).is_none());
    }
}

#[test]
fn the_interactive_missing_key_text_for_a_configured_provider_names_its_key() {
    assert_eq!(
        missing_prompt_credential_message(openrouter(), &openrouter_reading_its_variable()),
        "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
    );
    assert_eq!(
        missing_prompt_credential_message(ProviderId::Gateway, &openrouter_reading_its_variable()),
        MISSING_INTERACTIVE_CREDENTIAL_MESSAGE
    );
}
