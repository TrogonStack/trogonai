//! Unit tests for the `surface::support` module.

use std::cell::RefCell;
use std::rc::Rc;

use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_types::provider::ProviderId;
use trogonai_harness_types::{ModeId, OutputFormat};

use super::{
    InvalidLoginProviderArgs, parse_login_provider, select_catalog_model, workflow_config,
    workflow_config_with_launch_modifiers, write_lookup_failure, write_session_detail_failure,
};
use crate::surface::parse::{LaunchModifiers, WriteFn};
use crate::surface::test_config::TestConfigDeps;
use std::path::PathBuf;
use trogonai_harness_config::context_limits::{Limit, LimitOverride, Name as ContextLimitName};

/// A [`WriteFn`] that appends every write to a shared buffer, and a
/// handle to read it back.
fn capture() -> (WriteFn, Rc<RefCell<String>>) {
    let written = Rc::new(RefCell::new(String::new()));
    let sink = written.clone();
    let write: WriteFn = Rc::new(move |text: &str| {
        sink.borrow_mut().push_str(text);
        Ok(())
    });
    (write, written)
}

#[test]
fn session_detail_failures_separate_corruption_from_unsupported_schema() {
    let (stdout, stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    write_session_detail_failure(
        &stdout,
        &stderr,
        "broken-session",
        "InvalidSessionFormat",
        OutputFormat::Text,
    )
    .expect("a capturing write cannot fail");
    assert_eq!(*stdout_written.borrow(), "");
    assert_eq!(
        *stderr_written.borrow(),
        "trogonai-agent session: session broken-session is corrupt; run `trogonai-agent session recover \
             broken-session`\n"
    );

    let (stdout, stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    write_session_detail_failure(
        &stdout,
        &stderr,
        "broken-session",
        "InvalidSessionFormat",
        OutputFormat::Json,
    )
    .expect("a capturing write cannot fail");
    assert_eq!(*stderr_written.borrow(), "");
    assert!(stdout_written.borrow().contains(
        "\"error\":\"session broken-session is corrupt; run `trogonai-agent session recover \
             broken-session`\""
    ));
    assert!(stdout_written.borrow().contains("\"code\":\"InvalidSessionFormat\""));

    let (stdout, stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    write_session_detail_failure(
        &stdout,
        &stderr,
        "future-session",
        "UnsupportedSessionSchema",
        OutputFormat::Text,
    )
    .expect("a capturing write cannot fail");
    assert_eq!(*stdout_written.borrow(), "");
    assert_eq!(
        *stderr_written.borrow(),
        "trogonai-agent session: session future-session uses an unsupported session version\n"
    );
}

#[test]
fn session_recovery_boundary_failures_keep_stable_text_and_json_guidance() {
    let (stdout, stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    write_lookup_failure(
        &stdout,
        &stderr,
        "session",
        "SessionRecoveryBoundaryInvalid",
        OutputFormat::Text,
    )
    .expect("a capturing write cannot fail");
    assert_eq!(*stdout_written.borrow(), "");
    assert_eq!(
        *stderr_written.borrow(),
        "trogonai-agent session: no exact trustworthy recovery boundary was found; the source was \
             left unchanged\n"
    );

    let (stdout, stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    write_lookup_failure(
        &stdout,
        &stderr,
        "session",
        "SessionRecoveryBoundaryInvalid",
        OutputFormat::Json,
    )
    .expect("a capturing write cannot fail");
    assert_eq!(*stderr_written.borrow(), "");
    assert!(
        stdout_written
            .borrow()
            .contains("\"code\":\"SessionRecoveryBoundaryInvalid\"")
    );
    assert!(stdout_written.borrow().contains(
        "\"error\":\"no exact trustworthy recovery boundary was found; the source was \
             left unchanged\""
    ));
}

#[test]
fn a_missing_home_prefixes_its_text_message_with_the_caller_supplied_kind() {
    let (stdout, _stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    write_lookup_failure(&stdout, &stderr, "sessions", "HomeNotSet", OutputFormat::Text)
        .expect("a capturing write cannot fail");
    assert_eq!(*stderr_written.borrow(), "trogonai-agent sessions: HOME is not set\n");
}

#[test]
fn an_unrecognized_lookup_failure_is_left_for_the_caller_to_handle() {
    let (stdout, stdout_written) = capture();
    let (stderr, stderr_written) = capture();
    let handled = write_lookup_failure(&stdout, &stderr, "session", "SomeUnrelatedError", OutputFormat::Text)
        .expect("a capturing write cannot fail");
    assert!(!handled);
    assert_eq!(*stdout_written.borrow(), "");
    assert_eq!(*stderr_written.borrow(), "");
}

#[test]
fn workflow_config_does_not_carry_placeholder_gateway_tools() {
    let deps = TestConfigDeps::new();
    let resolver = deps.credential_resolver();
    let surface_cfg = deps.config(&resolver);

    let cfg = workflow_config(&surface_cfg);

    assert_eq!(cfg.default_model, "rust-model");
    assert_eq!(cfg.gateway_chat_url, surface_cfg.launch.gateway_chat_url.as_str());
    assert_eq!(
        cfg.mode_registry.default_mode(),
        Some(&ModeId::new("surface").expect("a valid mode id"))
    );
    assert!(matches!(
        (cfg.load_mcp_runtime)(trogonai_harness_mcp::elicitation::Capabilities::default()),
        Ok(None)
    ));
    assert!(cfg.session_title_generation);

    // All three check the workflow-config *result*, and `ask::run::Config` carries neither a `skill_root_policy` nor a `devbox_provider` field (see the doc comments on `workflow_config` and on `ask::run::Config` itself), and `trogonai_harness_gateway::GatewayProvider` has no chat-url-resolve seam to probe. Unexpressible for the same reason as the two `@hasField` checks above.
}

#[test]
fn a_headless_run_whose_launch_sets_no_step_cap_gets_the_headless_one() {
    use trogonai_harness_config::{DEFAULT_HEADLESS_STEPS, MaxAgentSteps};
    let deps = TestConfigDeps::new();
    let resolver = deps.credential_resolver();
    let mut surface_cfg = deps.config(&resolver);

    surface_cfg.launch.default_agent_step_limit = MaxAgentSteps::Unbounded;
    assert_eq!(
        workflow_config(&surface_cfg).default_agent_step_limit,
        DEFAULT_HEADLESS_STEPS
    );

    surface_cfg.launch.default_agent_step_limit = MaxAgentSteps::from_count(7);
    assert_eq!(
        workflow_config(&surface_cfg).default_agent_step_limit,
        MaxAgentSteps::from_count(7),
        "a tighter launch cap stays"
    );
}

#[test]
fn workflow_config_preserves_a_disabled_session_title_setting() {
    let deps = TestConfigDeps::new();
    let resolver = deps.credential_resolver();
    let mut surface_cfg = deps.config(&resolver);
    surface_cfg.session_titles = false;

    assert!(!workflow_config(&surface_cfg).session_title_generation);
}

#[test]
fn workflow_config_with_launch_modifiers_fills_in_only_the_three_modifier_fields() {
    let deps = TestConfigDeps::new();
    let resolver = deps.credential_resolver();
    let surface_cfg = deps.config(&resolver);

    let modifiers = LaunchModifiers {
        context_limit_overrides: vec![LimitOverride {
            name: ContextLimitName::SkillDescriptionBytes,
            limit: Limit::Bytes(4096),
        }],
        additional_directories: vec![PathBuf::from("/extra")],
        saved_directories_suppressed: true,
        ..LaunchModifiers::default()
    };

    let plain = workflow_config(&surface_cfg);
    let with_modifiers = workflow_config_with_launch_modifiers(&surface_cfg, &modifiers);

    assert_eq!(
        with_modifiers.context_limit_overrides,
        modifiers.context_limit_overrides
    );
    assert_eq!(with_modifiers.additional_directories, modifiers.additional_directories);
    assert!(with_modifiers.saved_directories_suppressed);

    // Everything else is untouched from `workflow_config`'s own result.
    assert_eq!(with_modifiers.default_model, plain.default_model);
    assert_eq!(with_modifiers.gateway_chat_url, plain.gateway_chat_url);
}

fn catalog_entry(id: &str) -> CatalogEntry {
    CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: trogonai_harness_types::ModelId::new(id).expect("a static model id"),
        model_type: String::new(),
        released: 0,
        has_tool_use: false,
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

#[test]
fn parse_login_provider_accepts_no_words_or_one_known_slug() {
    assert_eq!(parse_login_provider(&[]).expect("empty rest"), None);
    assert_eq!(
        parse_login_provider(&["vercel".to_owned()]).expect("vercel"),
        Some(ProviderId::Gateway)
    );
    assert_eq!(
        parse_login_provider(&["codex".to_owned()]).expect("codex"),
        Some(ProviderId::Codex)
    );
    assert_eq!(
        parse_login_provider(&["grok".to_owned()]).expect("grok"),
        Some(ProviderId::Grok)
    );
}

#[test]
fn parse_login_provider_rejects_unknown_or_multiple_words() {
    assert_eq!(parse_login_provider(&["wat".to_owned()]), Err(InvalidLoginProviderArgs));
    assert_eq!(
        parse_login_provider(&["codex".to_owned(), "extra".to_owned()]),
        Err(InvalidLoginProviderArgs)
    );
    assert_eq!(
        parse_login_provider(&["custom".to_owned()]),
        Err(InvalidLoginProviderArgs),
        "configured providers authenticate through settings, not trogonai-agent login"
    );
}

#[test]
fn select_catalog_model_keeps_a_saved_id_the_catalog_still_offers() {
    let entries = [catalog_entry("alpha"), catalog_entry("beta")];

    assert_eq!(select_catalog_model(&entries, Some("beta")), Some("beta"));
}

#[test]
fn select_catalog_model_falls_back_to_the_first_entry_or_nothing() {
    let entries = [catalog_entry("alpha"), catalog_entry("beta")];

    assert_eq!(select_catalog_model(&entries, Some("gone")), Some("alpha"));
    assert_eq!(select_catalog_model(&[], Some("alpha")), None);
    assert_eq!(select_catalog_model(&[], None), None);
}
