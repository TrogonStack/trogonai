use std::sync::Arc;

use trogonai_harness_agent::context_contract::{
    ContextProvider, ProviderContext, StaticContextInput, TransientContextInput, no_applicable_project_context,
};
use trogonai_harness_agent::prompt_queue::{AgentTurnSettings, PermissionSnapshot, PromptRoute};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RuntimeConfig};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_gateway::ChatUrl;
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogRequest};
use trogonai_harness_host::CancelToken;
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{Credential, ToolCallId};
use trogonai_harness_workspace::root::WorkspaceRoot;

use super::*;

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call").expect("valid id"),
        ToolName::new(name).expect("valid name"),
        arguments_json.to_owned(),
    )
}

fn runtime<'a>(registry: &'a Registry) -> AppAgentRuntime<'a> {
    AppAgentRuntime::new(registry, "/tmp/workspace", None)
}

#[test]
fn active_completed_denied_and_invalid_labels_match_the_interactive_surface() {
    let mut registry = trogonai_harness_tools::builtin_registry("/tmp/skills");
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "shell carries a terminal owner seam that is not Send/Sync on an ACP host"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new());
    registry.register(shell).expect("shell has a distinct name");
    let runtime = runtime(&registry);
    let terminal = call("shell", r#"{"action":"run","command":"cargo test"}"#);

    assert!(runtime.describe(&terminal, None, &[]).contains("● Running"));
    assert!(runtime.describe_completed(&terminal, None, &[]).contains("● Ran"));
    assert!(
        runtime
            .describe_denied(&terminal, None, "Denied", &[])
            .contains("● Denied")
    );
    assert_eq!(runtime.describe(&call("memory", "{"), None, &[]), "● Working…\x1b[0m");
}

#[test]
fn a_saved_output_read_row_names_the_command_it_reads_back() {
    let registry = trogonai_harness_tools::builtin_registry("/tmp/skills");
    let runtime = runtime(&registry);
    let read = call(
        "read_tool_result",
        r#"{"handle":"trogonai-command-replay-abc","start_byte":9}"#,
    );
    let generic = runtime.describe_completed(&read, None, &[]);
    assert!(!generic.contains("seq 1 6000"), "{generic:?}");

    let named = read.displayed_as(trogonai_harness_types::ResolvedDisplayTarget::new(
        "output of seq 1 6000",
    ));
    let row = runtime.describe_completed(&named, None, &[]);
    assert!(row.contains("output of seq 1 6000"), "{row:?}");
    assert!(!row.contains("trogonai-command-replay-abc"), "{row:?}");
    assert!(runtime.describe(&named, None, &[]).contains("output of seq 1 6000"));
}

#[test]
fn web_search_preserves_query_and_domain_filters() {
    let registry = trogonai_harness_tools::builtin_registry("/tmp/skills");
    let label = runtime(&registry).describe(
        &call(
            "web_search",
            r#"{"query":"current Rust release","allowed_domains":["rust-lang.org","github.com"]}"#,
        ),
        None,
        &[],
    );

    assert!(label.contains("Searching"));
    assert!(label.contains("current Rust release"));
    assert!(label.contains("allowed: rust-lang.org, github.com"));
}

struct OneDynamicTool;

impl DynamicToolAvailability for OneDynamicTool {
    fn has_tool(&self, name: &ToolName) -> bool {
        name.as_str() == "mcp_lookup"
    }
}

#[test]
fn only_advertised_and_available_mcp_tools_get_mcp_labels() {
    let registry = trogonai_harness_tools::builtin_registry("/tmp/skills");
    let dynamic = OneDynamicTool;
    let runtime = AppAgentRuntime::new(&registry, "/tmp/workspace", Some(&dynamic));
    let call = call("mcp_lookup", "{}");
    let advertised = [ToolName::new("mcp_lookup").expect("valid name")];

    assert_eq!(
        runtime.describe(&call, None, &advertised),
        "● Running MCP\x1b[0m \x1b[38;5;245mmcp_lookup\x1b[0m"
    );
    assert_eq!(
        runtime.describe_completed(&call, None, &advertised),
        "● Ran MCP\x1b[0m \x1b[38;5;245mmcp_lookup\x1b[0m"
    );
    assert_eq!(
        runtime.describe_denied(&call, None, "Denied", &advertised),
        "● Denied\x1b[0m \x1b[38;5;245mmcp_lookup\x1b[0m"
    );
}

#[test]
fn queued_context_wins_and_disabling_context_hides_both_snapshots() {
    let current = snapshot("current");
    let queued = snapshot("queued");

    assert_eq!(model_visible_project_context(true, Some(&queued), &current), "queued");
    assert_eq!(model_visible_project_context(false, Some(&queued), &current), "");
}

fn snapshot(content: &str) -> GatheredContextSnapshot {
    GatheredContextSnapshot {
        contribution: Some(trogonai_harness_agent::context_contract::GatheredContribution {
            provider_id: "test".to_owned(),
            content: content.to_owned(),
        }),
        ..GatheredContextSnapshot::default()
    }
}

#[derive(Debug)]
struct Notices;

#[async_trait::async_trait]
impl ContextProvider for Notices {
    fn id(&self) -> &str {
        "notices"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext {
            content: Some("fresh".to_owned()),
            notices: vec!["[context] check the rules".to_owned()],
            ..ProviderContext::default()
        }
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

#[test]
fn refresh_clears_disabled_context_and_projects_enabled_notices() {
    let registry = ContextRegistry::new(Arc::new(Notices));
    let limits = trogonai_harness_config::context_limits::Limits::default();
    let input = InitialContextInput {
        turn: trogonai_harness_agent::context_contract::ContextTurnId::scoped("trogonai-core-test", 1),
        workspace_root: std::path::Path::new("/tmp/workspace"),
        access_scope: None,
        targets: &[],
        omissions: &[],
        omission_summary: None,
        context_limits: &limits,
        bounded_reconstruction: false,
    };

    let disabled = futures_executor::block_on(refresh_project_context(false, &registry, &input));
    assert_eq!(disabled, ContextRefresh::default());

    let enabled = futures_executor::block_on(refresh_project_context(true, &registry, &input));
    assert_eq!(enabled.snapshot.model_visible_text(), "fresh");
    assert_eq!(enabled.notices[0].body, "check the rules");
    assert_eq!(enabled.notices[0].tone, NoticeTone::Warning);
}

fn queued_prompt() -> QueuedPrompt {
    let route = PromptRoute {
        model: ModelId::new("rust-model").expect("valid model"),
        authorization: Credential::new("secret").expect("valid credential").into(),
        credential_source: None,
    };
    QueuedPrompt::new(
        "do it",
        route,
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    )
}

#[test]
fn queued_settings_and_prompt_policy_replace_stale_live_config() {
    let mut queued = queued_prompt();
    queued.agent_settings = AgentTurnSettings {
        result_limit: OutputLimit { max_bytes: 8_192 },
        fast_mode: true,
        ..AgentTurnSettings::default()
    };
    let mut config = RuntimeConfig::new(GatewayTarget::new(ChatUrl::default(), 1), CancelToken::new());
    config.settings.result_limit = OutputLimit { max_bytes: 1_024 };
    let config = configure_queued_prompt(
        config,
        &queued,
        &PromptPolicy::new("system"),
        PromptSection {
            text: "skills".to_owned(),
            omitted_count: 2,
            ..PromptSection::default()
        },
        "explicit",
        "[]",
        "guidance",
    );

    assert_eq!(config.settings.result_limit.max_bytes, 8_192);
    assert!(config.settings.fast_mode);
    assert_eq!(config.preamble.system_prompt, "system");
    assert_eq!(config.preamble.custom_tool_guidance, "guidance");
    assert_eq!(config.preamble.skills_section, "skills");
    assert!(config.preamble.skills_omitted);
}

#[test]
fn provider_alias_uses_search_wording_without_registration() {
    assert!(trogonai_harness_tooling::is_provider_search_alias("parallel_search"));
    let registry = Registry::new();
    let label = runtime(&registry).describe(&call("parallel_search", "{}"), None, &[]);
    assert!(label.contains("Searching"));
    assert!(label.contains("web"));
}

#[test]
fn no_applicable_project_context_is_empty() {
    assert_eq!(no_applicable_project_context(), ProviderContext::default());
    assert!(WorkspaceRoot::new("/tmp/workspace").is_ok());
}

struct TwoModels;

#[async_trait::async_trait]
impl CatalogSource for TwoModels {
    async fn fetch(&self, _request: &CatalogRequest<'_>) -> Result<Vec<CatalogEntry>, CatalogFailure> {
        Ok(["provider/first", "provider/second"]
            .into_iter()
            .map(|id| CatalogEntry {
                name: None,
                premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
                id: ModelId::new(id).expect("valid model"),
                model_type: "language".to_owned(),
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
            })
            .collect())
    }
}

#[test]
fn model_id_loading_uses_the_injected_catalog_source() {
    let ids = futures_executor::block_on(fetch_model_ids(
        &TwoModels,
        CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        "/catalog",
    ))
    .expect("catalog loads");

    assert_eq!(
        ids.iter().map(ModelId::as_str).collect::<Vec<_>>(),
        ["provider/first", "provider/second"]
    );
}
