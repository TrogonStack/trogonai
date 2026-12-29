use std::cell::{Cell, RefCell};

use futures_executor::block_on;
use trogonai_harness_contracts::provider::{RequestOptions, VerifiedImages};
use trogonai_harness_contracts::{ApprovalPolicy, CallPresentation, HostToolExecutionPolicy, Tool};
use trogonai_harness_tooling::argument_mapping::ArgumentMapping;
use trogonai_harness_tooling::host_tool_runtime::HostToolDefinition;
use trogonai_harness_tooling::{GUIDANCE_SEPARATOR, split_host_definitions};
use trogonai_harness_tools::WebSearchTool;
use trogonai_harness_types::ToolActivityKind;

use super::*;

#[test]
fn uncertain_host_delivery_cannot_trigger_another_turn() {
    let code = ProviderError::WIT_OUTCOME_UNKNOWN;
    let error = error_from_wit(wit::ProviderError::Malformed(code.into()));
    assert!(matches!(error, ProviderError::OutcomeUnknown(_)));
    assert!(!error.is_retryable());
    for message in [format!("{code} "), format!("diagnostic {code}"), String::new()] {
        let error = error_from_wit(wit::ProviderError::Malformed(message.clone()));
        assert!(matches!(error, ProviderError::Malformed(detail) if detail == message));
    }
}

fn described(model: &str, efforts: &[&str]) -> wit::ModelCapabilities {
    wit::ModelCapabilities {
        premium_latency: wit::PremiumLatencyCapability::Unknown,
        model: model.to_owned(),
        reasoning: true,
        reasoning_efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
        fast_mode: true,
        tool_use: true,
        vision: false,
        file_input: false,
        web_search: false,
        explicit_caching: false,
        implicit_caching: true,
        context_window: 200_000,
        max_output_tokens: 0,
    }
}

#[test]
fn the_host_catalog_keeps_efforts_and_fast_mode_and_drops_what_is_unreadable() {
    let entry = catalog_entry_from_wit(described("rust/test1", &["low", "", "high"])).expect("a readable model");

    assert_eq!(entry.id.as_str(), "rust/test1");
    let efforts: Vec<_> = entry.reasoning_efforts.iter().map(ToString::to_string).collect();
    assert_eq!(efforts, ["low", "high"]);
    assert!(entry.supports_fast_mode);
    assert!(entry.has_implicit_caching);
    assert_eq!(entry.context_window, 200_000);
    assert!(catalog_entry_from_wit(described("", &["low"])).is_none());
}

#[test]
fn web_search_support_follows_the_hosts_declared_flag_for_the_matching_model() {
    let mut capable = described("rust/test1", &["low"]);
    capable.web_search = true;
    let entries = vec![described("other/model", &["low"]), capable];
    let model = ModelId::new("rust/test1").expect("a model id");

    assert!(web_search_supported_by(&entries, model.as_str()));
}

#[test]
fn web_search_support_is_false_when_the_host_does_not_declare_it() {
    let entries = vec![described("rust/test1", &["low"])];
    let model = ModelId::new("rust/test1").expect("a model id");

    assert!(!web_search_supported_by(&entries, model.as_str()));
}

#[test]
fn web_search_support_is_false_for_an_unlisted_model() {
    let entries = vec![described("other/model", &["low"])];
    let model = ModelId::new("rust/test1").expect("a model id");

    assert!(!web_search_supported_by(&entries, model.as_str()));
}

#[test]
fn a_cancelled_host_catalog_read_stays_a_cancellation() {
    assert_eq!(
        catalog_failure(&wit::ProviderError::Cancelled).category,
        FailureCategory::Cancellation
    );
    let refused = catalog_failure(&wit::ProviderError::Upstream(wit::UpstreamError {
        status: 503,
        message: String::new(),
    }));
    assert_eq!(refused.category, FailureCategory::GatewayUnavailable);
    assert_eq!(refused.http_status, Some(HttpStatus::new(503)));
    assert!(refused.retryable);
}

fn upstream(status: u16, message: &str) -> wit::ProviderError {
    wit::ProviderError::Upstream(wit::UpstreamError {
        status,
        message: message.to_owned(),
    })
}

fn transport(cause: wit::NetworkFailureCause, delivery: wit::Delivery) -> wit::ProviderError {
    wit::ProviderError::Transport(wit::TransportError {
        message: "connection lost".to_owned(),
        failure: wit::NetworkFailure { cause, delivery },
    })
}

#[test]
fn a_denied_host_catalog_offers_no_retry_and_no_public_fallback() {
    for error in [
        wit::ProviderError::Unauthorized("host provider is unavailable".to_owned()),
        upstream(401, ""),
        upstream(403, ""),
    ] {
        let failure = catalog_failure(&error);
        assert_eq!(failure.category, FailureCategory::Authentication);
        assert!(!failure.retryable);
        assert!(!failure.allows_public_fallback());
    }
    let quota = catalog_failure(&upstream(429, ProviderError::QUOTA_EXHAUSTED_BODY));
    assert_eq!(quota.category, FailureCategory::RateLimited);
    assert!(!quota.retryable);
    let missing = catalog_failure(&upstream(404, ""));
    assert_eq!(missing.category, FailureCategory::HttpStatus);
    assert!(!missing.retryable);
}

#[test]
fn an_interrupted_host_catalog_read_may_be_asked_again() {
    let failure = catalog_failure(&transport(
        wit::NetworkFailureCause::TransportInterrupted,
        wit::Delivery::PossiblySent,
    ));
    assert_eq!(failure.category, FailureCategory::Transport);
    assert!(failure.retryable);
}

fn capable(model: &str) -> wit::ModelCapabilities {
    wit::ModelCapabilities {
        web_search: true,
        ..described(model, &[])
    }
}

#[test]
fn web_search_stays_off_when_the_host_catalog_disagrees() {
    assert!(!web_search_supported_by(
        &[described("rust/test1", &[]), capable("rust/test1")],
        "rust/test1"
    ));
}

fn declared_web_search(provider_executed: bool) -> ProviderWebSearch {
    let tool = WebSearchTool::new();
    let split = split_host_definitions(vec![HostToolDefinition {
        spec: tool.spec().clone(),
        approval_policy: ApprovalPolicy::Standard,
        requires_approval: !provider_executed,
        available: true,
        provider_executed,
        runs_in_parallel: false,
        execution_policy: HostToolExecutionPolicy::default(),
        advertised: true,
        guidance: None,
        presentation: CallPresentation::new(ToolActivityKind::Command),
        file_mutation: None,
        arguments: ArgumentMapping::default(),
    }])
    .expect("a clean split");
    let web_search = ProviderWebSearch::default();
    for descriptor in &split.provider {
        web_search.declare(descriptor, &tool);
    }
    web_search
}

fn search_guidance() -> String {
    WebSearchTool::new().guidance().expect("web search guidance").to_owned()
}

fn searching(model: &str) -> ProviderRequest {
    let mut request = a_request();
    request.model = ModelId::new(model).unwrap();
    request.messages.insert(1, Message::system(search_guidance()));
    request.tools.push(WebSearchTool::new().spec().clone());
    request
}

type Catalog = Result<Vec<wit::ModelCapabilities>, wit::ProviderError>;

struct HostCatalog {
    answer: RefCell<Box<dyn Fn() -> Catalog>>,
    reads: Cell<usize>,
}

impl HostCatalog {
    fn new(answer: impl Fn() -> Catalog + 'static) -> Self {
        Self {
            answer: RefCell::new(Box::new(answer)),
            reads: Cell::new(0),
        }
    }

    fn becomes(&self, answer: impl Fn() -> Catalog + 'static) {
        *self.answer.borrow_mut() = Box::new(answer);
    }

    fn send(
        &self,
        web_search: &ProviderWebSearch,
        request: ProviderRequest,
    ) -> Result<wit::TurnRequest, ProviderError> {
        block_on(web_search.wire(request, || async {
            self.reads.set(self.reads.get() + 1);
            (self.answer.borrow())()
        }))
    }
}

fn advertises_search(wire: &wit::TurnRequest) -> bool {
    let tool = wire.tools.advertised.iter().any(|tool| tool.name == "web_search");
    let guidance = search_guidance();
    let guided = wire
        .instructions
        .iter()
        .any(|instruction| matches!(instruction, wit::Message::System(text) if text.contains(&guidance)));
    assert_eq!(tool, guided, "the schema and its guidance travel together");
    tool
}

fn instructions(wire: &wit::TurnRequest) -> Vec<&str> {
    wire.instructions
        .iter()
        .map(|instruction| match instruction {
            wit::Message::System(text) => text.as_str(),
            _ => panic!("an instruction is a system message"),
        })
        .collect()
}

#[test]
fn provider_web_search_follows_the_model_of_each_request() {
    let web_search = declared_web_search(true);
    let host = HostCatalog::new(|| Ok(vec![described("plain/model", &[]), capable("search/model")]));

    for (model, offered) in [
        ("plain/model", false),
        ("search/model", true),
        ("plain/model", false),
        ("unlisted/model", false),
        ("search/model", true),
    ] {
        let wire = host.send(&web_search, searching(model)).unwrap();
        assert_eq!(wire.model, model);
        assert_eq!(advertises_search(&wire), offered, "{model}");
        assert_eq!(wire.tools.advertised[0].name, "read_file");
        if !offered {
            assert_eq!(instructions(&wire), ["local instructions"]);
        }
    }
}

#[test]
fn provider_web_search_follows_a_catalog_that_changes_under_one_model() {
    let web_search = declared_web_search(true);
    let host = HostCatalog::new(|| Ok(vec![described("search/model", &[])]));
    assert!(!advertises_search(
        &host.send(&web_search, searching("search/model")).unwrap()
    ));

    host.becomes(|| Ok(vec![capable("search/model")]));
    assert!(advertises_search(
        &host.send(&web_search, searching("search/model")).unwrap()
    ));

    host.becomes(|| Ok(Vec::new()));
    assert!(!advertises_search(
        &host.send(&web_search, searching("search/model")).unwrap()
    ));

    host.becomes(|| Ok(vec![capable("search/model")]));
    assert!(advertises_search(
        &host.send(&web_search, searching("search/model")).unwrap()
    ));

    host.becomes(|| Err(wit::ProviderError::Unauthorized("revoked".to_owned())));
    assert!(!advertises_search(
        &host.send(&web_search, searching("search/model")).unwrap()
    ));
    assert_eq!(host.reads.get(), 5);
}

#[test]
fn a_denied_or_failed_catalog_withholds_provider_web_search_and_cancellation_stops() {
    let web_search = declared_web_search(true);
    for failure in [
        || wit::ProviderError::Unauthorized("denied".to_owned()),
        || upstream(403, ""),
        || upstream(503, ""),
        || wit::ProviderError::Malformed("unreadable".to_owned()),
    ] {
        let host = HostCatalog::new(move || Err(failure()));
        let wire = host.send(&web_search, searching("search/model")).unwrap();
        assert!(!advertises_search(&wire));
    }

    let host = HostCatalog::new(|| Err(wit::ProviderError::Cancelled));
    assert!(matches!(
        host.send(&web_search, searching("search/model")),
        Err(ProviderError::Cancelled)
    ));

    let host = HostCatalog::new(|| Ok(vec![described("plain/model", &[])]));
    let mut named = searching("plain/model");
    named.tool_choice = ToolChoice::Named(ToolName::new("web_search").unwrap());
    assert!(matches!(
        host.send(&web_search, named),
        Err(ProviderError::BadRequest(_))
    ));
}

fn requiring_a_tool(model: &str) -> ProviderRequest {
    ProviderRequest {
        tool_choice: ToolChoice::Required,
        ..searching(model)
    }
}

#[test]
fn a_required_tool_call_is_refused_when_withheld_web_search_was_the_only_tool() {
    let web_search = declared_web_search(true);
    let host = HostCatalog::new(|| Ok(vec![described("plain/model", &[]), capable("search/model")]));
    let only_search = |model: &str| {
        let mut request = requiring_a_tool(model);
        request.tools.retain(|tool| tool.name.as_str() == "web_search");
        request
    };

    assert!(matches!(
        host.send(&web_search, only_search("plain/model")),
        Err(ProviderError::BadRequest(_))
    ));

    let wire = host.send(&web_search, only_search("search/model")).unwrap();
    assert!(advertises_search(&wire));
    assert!(matches!(wire.tool_choice, wit::ToolChoice::Required));

    let mut optional = only_search("plain/model");
    optional.tool_choice = ToolChoice::Auto;
    assert!(host.send(&web_search, optional).unwrap().tools.advertised.is_empty());
}

#[test]
fn a_required_tool_call_stays_required_when_another_tool_remains() {
    let web_search = declared_web_search(true);
    let host = HostCatalog::new(|| Ok(vec![described("plain/model", &[])]));

    let wire = host.send(&web_search, requiring_a_tool("plain/model")).unwrap();
    assert!(!advertises_search(&wire));
    assert_eq!(wire.tools.advertised[0].name, "read_file");
    assert!(matches!(wire.tool_choice, wit::ToolChoice::Required));

    let mut dynamic = requiring_a_tool("plain/model");
    dynamic.tools.retain(|tool| tool.name.as_str() == "web_search");
    dynamic.selected_dynamic.push(DynamicFunctionTool {
        name: ToolName::new("lookup").unwrap(),
        description: "Look up".to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        mcp_binding: None,
    });
    let wire = host.send(&web_search, dynamic).unwrap();
    assert!(wire.tools.advertised.is_empty());
    assert_eq!(wire.tools.selected_dynamic[0].name, "lookup");
    assert!(matches!(wire.tool_choice, wit::ToolChoice::Required));
}

#[test]
fn a_host_callback_named_web_search_is_left_alone() {
    let web_search = declared_web_search(false);
    let host = HostCatalog::new(|| Err(wit::ProviderError::Unauthorized("denied".to_owned())));
    let wire = host.send(&web_search, searching("plain/model")).unwrap();
    assert!(advertises_search(&wire));
    assert_eq!(host.reads.get(), 0);
}

#[test]
fn withholding_provider_web_search_keeps_the_rest_of_the_request() {
    let web_search = declared_web_search(true);
    let host = HostCatalog::new(|| Ok(vec![described("plain/model", &[])]));
    let guidance = search_guidance();
    for (joined, rest) in [
        (vec![guidance.as_str(), "after"], "after".to_owned()),
        (vec!["before", guidance.as_str()], "before".to_owned()),
        (
            vec!["before", guidance.as_str(), "after"],
            format!("before{GUIDANCE_SEPARATOR}after"),
        ),
    ] {
        let mut request = searching("plain/model");
        request.messages[1] = Message::system(joined.join(GUIDANCE_SEPARATOR));
        request.options.provider.routing = trogonai_harness_types::ProviderRouting::new(
            trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
            true,
        );
        request.selected_dynamic.push(DynamicFunctionTool {
            name: ToolName::new("web_search").unwrap(),
            description: "A server's search".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            mcp_binding: None,
        });
        request.tool_choice = ToolChoice::None;
        let wire = host.send(&web_search, request).unwrap();
        assert!(!advertises_search(&wire));
        assert_eq!(instructions(&wire), ["local instructions", rest.as_str()]);
        assert_eq!(wire.tools.selected_dynamic[0].name, "web_search");
        assert!(matches!(wire.tool_choice, wit::ToolChoice::None));
        assert_eq!(wire.options.provider.provider_order, ["azure"]);
        assert!(wire.options.provider.provider_strict);
    }
}

#[test]
fn a_request_without_provider_web_search_never_gains_it_or_reads_the_catalog() {
    let web_search = declared_web_search(true);
    let host = HostCatalog::new(|| Ok(vec![capable("openai/test"), capable("search/model")]));
    let wire = host.send(&web_search, a_request()).unwrap();
    assert!(!advertises_search(&wire));

    let profile = BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v1"}"#)).unwrap();
    profile.admit_prompt("hello", false).unwrap();
    let managed = profile.project(searching("search/model")).unwrap();
    let wire = host.send(&web_search, managed).unwrap();
    assert!(wire.tools.advertised.is_empty() && wire.instructions.is_empty());
    assert_eq!(host.reads.get(), 0);
}

#[test]
fn an_ineligible_premium_model_is_refused_without_asking_the_host() {
    let routing = trogonai_harness_types::ProviderRouting::gateway_default();
    let ineligible = ModelId::new("anthropic/model").unwrap();
    let answer = block_on(premium_capability_from_host(&ineligible, &routing, || async {
        Err(wit::ProviderError::Unauthorized("unavailable".to_owned()))
    }));
    assert!(matches!(answer, Ok(PremiumLatencyCapability::Unsupported)));

    let eligible = ModelId::new("openai/gpt-6-astra").unwrap();
    let answer = block_on(premium_capability_from_host(&eligible, &routing, || async {
        Err(wit::ProviderError::Cancelled)
    }));
    assert!(matches!(answer, Err(ProviderError::Cancelled)));
}

#[test]
fn a_model_the_host_does_not_serve_is_not_retried() {
    let rendered = trogonai_harness_gateway::error_message(
        HttpStatus::new(502),
        r#"{"error":{"code":"model_not_found","message":"unknown model"}}"#,
    );
    let missing = error_from_wit(upstream(502, &rendered));
    assert!(matches!(missing, ProviderError::BadRequest(_)), "{missing:?}");
    assert!(!missing.is_retryable());

    let denied = error_from_wit(wit::ProviderError::Unauthorized(
        "provider registration does not admit this model".to_owned(),
    ));
    assert!(matches!(denied, ProviderError::Unauthorized(_)));
    assert!(!denied.is_retryable());

    let unavailable = error_from_wit(upstream(503, "busy"));
    assert!(matches!(unavailable, ProviderError::Upstream { status: 503, .. }));
    assert!(unavailable.is_retryable());
}

#[test]
fn host_rate_limits_and_quota_keep_their_meaning() {
    assert!(matches!(
        error_from_wit(upstream(429, ProviderError::QUOTA_EXHAUSTED_BODY)),
        ProviderError::QuotaExhausted
    ));
    let limited = error_from_wit(wit::ProviderError::RateLimited(wit::RateLimited {
        retry_after_millis: Some(1500),
    }));
    assert!(matches!(
        limited,
        ProviderError::RateLimited { retry_after: Some(wait) } if wait == Duration::from_millis(1500)
    ));
}

fn a_request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("openai/test").unwrap(),
        messages: vec![Message::system("local instructions"), Message::user("hello")],
        tools: vec![ToolSpec {
            name: ToolName::new("read_file").unwrap(),
            description: "Read a file".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        }],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions {
            retries: AttemptOwner::Agent,
            ..Default::default()
        },
        images: VerifiedImages::none(),
    }
}

#[test]
fn a_turn_crosses_to_the_host_with_its_model_route_and_retry_owner() {
    let mut request = a_request();
    request.options.provider.routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
        true,
    );
    request.options.deadline = Some(Duration::from_secs(3));
    let wire = request_to_wit(request).unwrap();

    assert_eq!(wire.model, "openai/test");
    assert_eq!(wire.instructions.len(), 1);
    assert_eq!(wire.messages.len(), 1);
    assert_eq!(wire.tools.advertised[0].name, "read_file");
    assert!(matches!(wire.options.retries, wit::AttemptOwner::Agent));
    assert_eq!(wire.options.deadline_millis, Some(3000));
    assert_eq!(wire.options.provider.provider_order, ["azure"]);
    assert!(wire.options.provider.provider_strict);

    let mut too_long = a_request();
    too_long.options.deadline = Some(Duration::MAX);
    assert!(matches!(request_to_wit(too_long), Err(ProviderError::BadRequest(_))));
}

#[test]
fn managed_text_reaches_the_host_without_tools_or_provider_options() {
    let profile = BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v1"}"#)).unwrap();
    profile.admit_prompt("hello", false).unwrap();
    let mut request = a_request();
    request.options.provider.fast = true;
    request.options.provider.prompt_caching = true;
    request.options.provider.service_tier = ServiceTierPreference::Ultrafast;
    let wire = request_to_wit(profile.project(request).unwrap()).unwrap();

    assert!(wire.instructions.is_empty());
    assert!(matches!(wire.messages.as_slice(), [wit::Message::User(user)] if user.content == "hello"));
    assert!(wire.tools.advertised.is_empty() && wire.tools.additional.is_empty());
    assert!(matches!(wire.tool_choice, wit::ToolChoice::None));
    assert!(!wire.options.provider.fast && !wire.options.provider.prompt_caching);
    assert!(matches!(
        wire.options.provider.service_tier,
        wit::ServiceTierPreference::Off
    ));
    assert!(wire.images.is_empty());

    let mut history = a_request();
    history
        .messages
        .insert(1, Message::assistant(Some("earlier".to_owned()), Vec::new()));
    assert!(profile.project(history).is_err());
    let mut named = a_request();
    named.tool_choice = ToolChoice::Named(ToolName::new("read_file").unwrap());
    assert!(profile.project(named).is_err());
    let mut dynamic = a_request();
    dynamic.selected_dynamic.push(DynamicFunctionTool {
        name: ToolName::new("lookup").unwrap(),
        description: "Look up".to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        mcp_binding: None,
    });
    assert!(profile.project(dynamic).is_err());
    assert!(BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v2"}"#)).is_err());
}
#[test]
fn premium_host_catalog_capability_requires_the_matching_model_and_admitted_routing() {
    let model = ModelId::new("openai/gpt-6-astra").unwrap();
    let routing = trogonai_harness_types::ProviderRouting::gateway_default();
    assert_eq!(
        premium_capability_from_catalog(&[], &model, &routing),
        PremiumLatencyCapability::Unknown
    );
    let mut entry = described(model.as_str(), &[]);
    entry.premium_latency = wit::PremiumLatencyCapability::Ultrafast;
    let entries = [entry];
    assert_eq!(
        premium_capability_from_catalog(&entries, &model, &routing),
        PremiumLatencyCapability::Ultrafast
    );
    let restricted = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["azure"]).unwrap(),
        true,
    );
    assert_eq!(
        premium_capability_from_catalog(&entries, &model, &restricted),
        PremiumLatencyCapability::Unsupported
    );
    let unlisted = ModelId::new("openai/gpt-6.1-sol").unwrap();
    assert_eq!(
        premium_capability_from_catalog(&entries, &unlisted, &routing),
        PremiumLatencyCapability::Unknown
    );
    let ineligible = ModelId::new("anthropic/model").unwrap();
    assert_eq!(
        premium_capability_from_catalog(&entries, &ineligible, &routing),
        PremiumLatencyCapability::Unsupported
    );
}

#[test]
fn host_catalog_preserves_premium_capability_without_enabling_a_preference() {
    let mut described = described("openai/gpt-6-astra", &[]);
    described.premium_latency = wit::PremiumLatencyCapability::Ultrafast;
    let entry = catalog_entry_from_wit(described).unwrap();
    assert_eq!(
        entry.premium_latency,
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
    );
    assert_eq!(
        entry.gateway_metadata().features.premium_latency,
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
    );
}

#[test]
fn managed_text_excludes_agent_defaults_and_refuses_history() {
    let request = || ProviderRequest {
        model: ModelId::new("openai/test").unwrap(),
        messages: vec![Message::system("local instructions"), Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions {
            retries: AttemptOwner::Agent,
            max_output_tokens: Some(32768),
            deadline: Some(Duration::from_secs(2)),
            ..Default::default()
        },
        images: VerifiedImages::none(),
    };
    let ordinary = BoundRequestProfile::parse(None).unwrap().project(request()).unwrap();
    assert_eq!(ordinary.messages.len(), 2);
    assert_eq!(ordinary.options.max_output_tokens, Some(32768));
    assert!(BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":false}"#)).is_err());
    let profile = BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v1"}"#)).unwrap();
    assert!(profile.project(request()).is_err());
    assert!(profile.admit_prompt("", false).is_err());
    assert!(profile.admit_prompt("hello", true).is_err());
    profile.clone().admit_prompt("hello", false).unwrap();
    assert!(profile.admit_prompt("other", false).is_err());
    let text = profile.project(request()).unwrap();
    assert_eq!(text.messages, vec![Message::user("hello")]);
    assert_eq!(text.options.max_output_tokens, None);
    assert_eq!(text.options.deadline, Some(Duration::from_secs(2)));
    assert_eq!(text.options.retries, AttemptOwner::Agent);
    assert_eq!(text.tool_choice, ToolChoice::None);
    for mutation in 0..5 {
        let mut other = request();
        match mutation {
            0 => other.messages.push(Message::user("second")),
            1 => other.messages.push(Message::system("trailing")),
            2 => other.tool_choice = ToolChoice::Required,
            3 => other.options.vision = VisionMode::Required,
            _ => other.messages.clear(),
        }
        assert!(profile.project(other).is_err());
    }
}

#[test]
fn managed_text_preserves_the_submitted_utf8_boundary_before_local_notes() {
    let profile = BoundRequestProfile::parse(Some(br#"{"providerRequestProfile":"managed-user-text-v1"}"#)).unwrap();
    let original = "hello\n\n<context>literal</context>\n雪";
    profile.admit_prompt(original, false).unwrap();
    let project = |text: &str| {
        profile.project(ProviderRequest {
            model: ModelId::new("openai/test").unwrap(),
            messages: vec![Message::user(text)],
            tools: Vec::new(),
            selected_dynamic: Vec::new(),
            tool_choice: ToolChoice::Auto,
            options: RequestOptions::default(),
            images: VerifiedImages::none(),
        })
    };
    let projected = project(&format!("{original}\n\nlocal context")).unwrap();
    assert_eq!(projected.messages, vec![Message::user(original)]);
    assert!(project(&original.replace("hello", "other")).is_err());
    assert!(project(&format!("{original}more")).is_err());
    assert!(project(&original.replace('雪', "🌲")).is_err());
    assert!(project("short").is_err());
}
