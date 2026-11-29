use std::sync::Mutex;
use trogonai_harness_auth::PickerParent;

use trogonai_harness_auth::{CredentialError, SelectedCredential};
use trogonai_harness_host::{NoUrlOpener, SecretError};
use trogonai_harness_types::Credential;

use super::*;
use trogonai_harness_auth::ProviderSwitchIntent;
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_types::ModelId;

const NOW: UnixMillis = UnixMillis::new(1_700_000_000_000);

#[derive(Debug)]
struct Machine {
    source: Mutex<Option<CredentialSource>>,
    loads: Mutex<usize>,
}

impl Machine {
    fn holding(source: Option<CredentialSource>) -> Self {
        Self {
            source: Mutex::new(source),
            loads: Mutex::new(0),
        }
    }

    fn loads(&self) -> usize {
        *self.loads.lock().expect("test lock")
    }
}

#[async_trait]
impl CredentialDirectory for Machine {
    async fn source_exists(&self, source: CredentialSource) -> bool {
        *self.source.lock().expect("test lock") == Some(source)
    }

    async fn load_source(
        &self,
        source: CredentialSource,
        _cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError> {
        *self.loads.lock().expect("test lock") += 1;
        if *self.source.lock().expect("test lock") != Some(source) {
            return Ok(None);
        }
        Ok(Some(SelectedCredential::new(
            Credential::new("rust-fixture-key").expect("a credential"),
            source,
        )))
    }
}

#[derive(Debug, Default)]
struct AppEffects {
    notices: Vec<SemanticNotice>,
    renders: Vec<AuthRender>,
    remembered: Vec<CredentialSource>,
    forgets: usize,
    flushes: usize,
    changes: usize,
}

#[async_trait(?Send)]
impl Effects for AppEffects {
    type Error = SecretError;

    async fn write_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice);
        Ok(())
    }

    fn request_render(&mut self, render: AuthRender) {
        self.renders.push(render);
    }

    async fn flush_before_external_work(&mut self) -> Result<(), Self::Error> {
        self.flushes += 1;
        Ok(())
    }

    async fn remember_source(&mut self, source: CredentialSource) {
        self.remembered.push(source);
    }

    async fn forget_source(&mut self) {
        self.forgets += 1;
    }

    fn credential_changed(&mut self, _auth: &AuthRuntime, _now: UnixMillis) {
        self.changes += 1;
    }
}

fn run<F: std::future::Future>(future: F) -> F::Output {
    futures_executor::block_on(future)
}

fn runtime() -> Runtime {
    Runtime::new(RuntimeProfile::NATIVE)
}

#[test]
fn oauth_gating_accepts_native_or_js_host_auth_and_rejects_neither() {
    assert!(Runtime::new(RuntimeProfile::NATIVE).oauth_auth_enabled());
    assert!(Runtime::new(RuntimeProfile::WASM).oauth_auth_enabled());
    let neither = RuntimeProfile::WASM.without(&[Capability::JsHostAuth]);
    assert!(!Runtime::new(neither).oauth_auth_enabled());
}

#[test]
fn unavailable_source_preserves_the_active_source_and_preference() {
    let machine = Machine::holding(Some(CredentialSource::AiGatewayApiKey));
    let mut auth = AuthRuntime::new();
    run(auth.select_source(CredentialSource::AiGatewayApiKey, &machine, &CancelToken::new())).expect("source reads");
    let mut effects = AppEffects::default();

    run(runtime().apply_source_choice(
        &mut auth,
        CredentialSource::StoredKey,
        &machine,
        &CancelToken::new(),
        NOW,
        &mut effects,
    ))
    .expect("notice writes");

    assert_eq!(auth.credential_source(), Some(CredentialSource::AiGatewayApiKey));
    assert!(effects.remembered.is_empty());
    assert_eq!(effects.changes, 0);
    assert_eq!(
        effects.notices[0].body,
        "That credential is no longer available. The current source is unchanged."
    );
}

#[test]
fn completed_source_switch_invalidates_once_and_remembers_once() {
    let machine = Machine::holding(Some(CredentialSource::StoredKey));
    let mut auth = AuthRuntime::new();
    let mut effects = AppEffects::default();

    run(runtime().apply_source_choice(
        &mut auth,
        CredentialSource::StoredKey,
        &machine,
        &CancelToken::new(),
        NOW,
        &mut effects,
    ))
    .expect("source changes");

    assert_eq!(effects.changes, 1);
    assert_eq!(effects.remembered, [CredentialSource::StoredKey]);
    assert_eq!(effects.notices.len(), 1);
}

#[test]
fn successful_api_key_save_is_remembered_even_when_live_state_is_unchanged() {
    let auth = AuthRuntime::new();
    let mut effects = AppEffects::default();

    run(runtime().apply_api_key_save_result(&auth, SaveResult::Saved { adopted: false }, NOW, &mut effects))
        .expect("notice writes");

    assert_eq!(effects.remembered, [CredentialSource::StoredKey]);
    assert_eq!(effects.changes, 0);
}

#[test]
fn rejected_api_key_does_not_persist_a_source() {
    let auth = AuthRuntime::new();
    let mut effects = AppEffects::default();

    run(runtime().apply_api_key_save_result(&auth, SaveResult::GatewayRefused, NOW, &mut effects))
        .expect("notice writes");

    assert!(effects.remembered.is_empty());
    assert!(effects.notices[0].body.contains("Nothing was stored"));
}

#[test]
fn api_key_entry_consumes_bytes_and_hands_the_key_over_on_enter() {
    let auth = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    picker.open_api_key(PickerParent::Root);
    let mut effects = AppEffects::default();

    let typed = run(runtime().route_picker_byte(&auth, &mut picker, b'x', &NoUrlOpener, &mut effects));
    assert!(typed.consumed);
    assert!(typed.submitted_api_key.is_none());

    let submitted = run(runtime().route_picker_byte(&auth, &mut picker, b'\n', &NoUrlOpener, &mut effects));
    assert!(submitted.consumed);
    assert_eq!(submitted.submitted_api_key.expect("the submitted key").expose(), b"x");
    assert_eq!(effects.renders, [AuthRender::Footer, AuthRender::Footer]);
}

#[test]
fn escape_routing_defers_escape_but_absorbs_other_decoded_actions() {
    let mut picker = PickerRuntime::new();
    picker.open_api_key(PickerParent::Root);

    assert!(!runtime().route_picker_escape_action(&picker, true));
    assert!(runtime().route_picker_escape_action(&picker, false));

    picker.close();
    assert!(!runtime().route_picker_escape_action(&picker, false));
}

#[test]
fn missing_interactive_credential_reopens_onboarding_or_explains_the_skip() {
    let machine = Machine::holding(None);
    let mut auth = AuthRuntime::new();
    let mut picker = PickerRuntime::new();
    let mut effects = AppEffects::default();

    assert!(
        !run(runtime().ensure_prompt_credential(&mut auth, &mut picker, &machine, &mut effects,))
            .expect("picker opens")
    );
    assert!(picker.view(&auth).active);
    assert!(effects.notices.is_empty());

    picker.close();
    auth.skip_onboarding();
    assert!(
        !run(runtime().ensure_prompt_credential(&mut auth, &mut picker, &machine, &mut effects,))
            .expect("notice writes")
    );
    assert_eq!(
        effects.notices[0].body,
        trogonai_harness_auth::MISSING_INTERACTIVE_CREDENTIAL_MESSAGE
    );
}

#[test]
fn prompt_admission_retries_a_crossed_readiness_boundary() {
    let machine = Machine::holding(Some(CredentialSource::TrogonaiLogin));
    let mut auth = AuthRuntime::new();
    run(auth.select_source(CredentialSource::TrogonaiLogin, &machine, &CancelToken::new())).expect("source reads");
    let mut picker = PickerRuntime::new();
    let mut effects = AppEffects::default();

    assert!(
        run(runtime().prepare_prompt_credential(
            &mut auth,
            &mut picker,
            &machine,
            &CancelToken::new(),
            NOW,
            &mut effects,
        ))
        .expect("credential refreshes")
    );
    assert!(machine.loads() >= 2);
    assert!(effects.notices.is_empty());
}

#[test]
fn select_catalog_model_prefers_primary_then_secondary_then_first() {
    fn entry(id: &str) -> CatalogEntry {
        CatalogEntry {
            name: None,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id: ModelId::new(id).expect("model id"),
            model_type: String::new(),
            released: 0,
            has_tool_use: true,
            has_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_fast_mode: false,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 0,
            max_tokens: 0,
            web_search_price: None,
        }
    }

    let entries = [entry("first"), entry("current"), entry("saved")];

    assert_eq!(
        select_catalog_model(&entries, Some("current"), Some("saved")),
        Some("current")
    );
    assert_eq!(
        select_catalog_model(&entries, Some("missing"), Some("saved")),
        Some("saved")
    );
    assert_eq!(
        select_catalog_model(&entries, Some("missing"), Some("also-missing")),
        Some("first")
    );
    assert_eq!(select_catalog_model(&[], Some("current"), Some("saved")), None);
}

#[test]
fn provider_failure_message_follows_the_switch_intent() {
    assert_eq!(
        provider_failure_message(ProviderSwitchIntent::Manual, PROVIDER_BUSY_MESSAGE, "after oauth"),
        PROVIDER_BUSY_MESSAGE
    );
    assert_eq!(
        provider_failure_message(ProviderSwitchIntent::PostOauth, PROVIDER_BUSY_MESSAGE, "after oauth"),
        "after oauth"
    );
}

#[test]
fn prompt_refresh_failure_is_recoverable_and_detail_free() {
    let machine = Machine::holding(None);
    let mut auth = AuthRuntime::new();
    auth.adopt(SelectedCredential {
        token: Credential::new("expired").expect("a credential"),
        source: CredentialSource::TrogonaiLogin,
        account_id: None,
        team_id: None,
        team_slug: None,
        refresh_after: Some(UnixMillis::new(NOW.as_millis() - 1)),
    });
    let mut picker = PickerRuntime::new();
    let mut effects = AppEffects::default();

    assert!(
        !run(runtime().prepare_prompt_credential(
            &mut auth,
            &mut picker,
            &machine,
            &CancelToken::new(),
            NOW,
            &mut effects,
        ))
        .expect("failure recovers")
    );
    assert!(picker.view(&auth).active);
    assert!(effects.notices[0].body.contains("Choose another source"));
    assert!(!effects.notices[0].body.contains("SessionGone"));
    assert_eq!(effects.renders, [AuthRender::Footer]);
}
