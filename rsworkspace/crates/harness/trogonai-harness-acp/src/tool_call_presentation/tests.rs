use std::sync::Arc;

use trogonai_harness_contracts::presentation::CallPresentation;
use trogonai_harness_contracts::{
    DenialReason, PermissionDenied, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter, Tracer};
use trogonai_harness_types::{ToolActivityKind, ToolCallId, ToolName};

use super::*;

fn acp_tracer() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(ACP_TRACE_SCOPE)))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn shell_content(output: &str) -> Option<String> {
    let (tracer, _sink) = acp_tracer();
    shell_update_content_text("shell", output, &tracer)
}

#[test]
fn shell_update_content_shows_the_command_output_instead_of_the_result_json() {
    assert_eq!(
            shell_content(
                r#"{"session_id":null,"state":"completed","output_truncated":false,"exit_code":0,"output_delta":"hello-42\n"}"#
            )
            .as_deref(),
            Some("hello-42\n")
        );
    assert_eq!(
        shell_content(r#"{"state":"completed","output_truncated":false,"exit_code":4,"output_delta":""}"#).as_deref(),
        Some("")
    );
    assert_eq!(
            shell_content(
                r#"{"state":"completed","output_delta":"hello\n","notice":"shell snapshot unavailable (x); startup files run for every command"}"#
            )
            .as_deref(),
            Some("shell snapshot unavailable (x); startup files run for every command\nhello\n")
        );
    assert_eq!(
        shell_content(r#"{"state":"completed","output_delta":",\"notice\":\"x\""}"#).as_deref(),
        Some(",\"notice\":\"x\"")
    );
}

#[test]
fn a_still_running_shell_update_names_the_session_it_keeps_running_under() {
    let running = r#"{"session_id":"shell-25","state":"running","output_delta":"compiling\n"}"#;
    assert_eq!(
        shell_content(running).as_deref(),
        Some("Still running in the background as shell-25.\ncompiling\n")
    );
    assert_eq!(running_shell_session("shell", running).as_deref(), Some("shell-25"));
    assert_eq!(running_shell_session("read_file", running), None);
    assert_eq!(
        running_shell_session(
            "shell",
            r#"{"session_id":"shell-25","state":"completed","output_delta":""}"#
        ),
        None
    );
}

#[test]
fn shell_update_content_keeps_the_preview_bound_and_marks_cut_output() {
    let long = "x".repeat(500);
    assert_eq!(
        shell_content(&format!(
            r#"{{"state":"completed","output_truncated":false,"output_delta":"{long}"}}"#
        ))
        .as_deref(),
        Some(format!("{}\n{SHELL_OUTPUT_CUT_MARKER}", "x".repeat(200)).as_str())
    );
    assert_eq!(
        shell_content(r#"{"state":"completed","output_truncated":true,"output_delta":"tail\n"}"#).as_deref(),
        Some(format!("tail\n{SHELL_OUTPUT_CUT_MARKER}").as_str())
    );
    assert_eq!(
        shell_content(r#"{"state":"completed","output_truncated":true,"output_delta":"ok\u0000binary"}"#).as_deref(),
        Some("binary or non-utf8 tool output omitted")
    );
}

#[test]
fn shell_update_content_leaves_other_results_to_the_generic_preview() {
    let (tracer, _sink) = acp_tracer();
    let result = r#"{"state":"completed","output_delta":"hello\n"}"#;
    assert_eq!(shell_update_content_text("read_file", result, &tracer), None);
    assert_eq!(shell_content(r#"{"exit_code":0}"#), None);
    assert_eq!(
        shell_content(
            r#"{"error":{"type":"tool_permission_denied","tool_name":"shell","message":"Permission denied by user"}}"#
        ),
        None
    );
    assert_eq!(
        shell_content(r#"{"state":"completed","output_delta":"cut mid-str"#),
        None
    );
    assert_eq!(shell_content("shell result is unavailable"), None);
}

#[test]
fn tool_update_content_text_clips_long_output_and_guards_unsafe_bytes() {
    let (tracer, _sink) = acp_tracer();
    let long = "x".repeat(500);
    assert_eq!(
        tool_update_content_text(false, &long, &tracer).len(),
        MAX_UPDATE_CONTENT_BYTES
    );
    assert_eq!(
        tool_update_content_text(false, "before\u{0}after", &tracer),
        "binary or non-utf8 tool output omitted"
    );
}

#[test]
fn tool_update_content_text_keeps_permission_and_review_failures_whole() {
    let (tracer, _sink) = acp_tracer();
    let denied = PermissionDenied::new(
        ToolName::new("run_command").expect("a tool name"),
        DenialReason::UserDenied,
    )
    .to_json();
    assert_eq!(tool_update_content_text(true, &denied, &tracer), denied.as_str());

    let held = r#"{"error":{"type":"tool_review_held","reason":"auto_denied"}}"#;
    assert_eq!(tool_update_content_text(true, held, &tracer), held);
}

#[test]
fn map_tool_kind_matches_the_contract_table() {
    assert_eq!(map_tool_kind("glob_files"), ToolCallKind::Read);
    assert_eq!(map_tool_kind("web_fetch"), ToolCallKind::Fetch);
    assert_eq!(map_tool_kind("shell"), ToolCallKind::Execute);
    assert_eq!(map_tool_kind("skill"), ToolCallKind::Other);
    assert_eq!(map_tool_kind("exa_search"), ToolCallKind::Search);
}

#[test]
fn describe_tool_title_uses_registry_presentation_when_present() {
    struct Labelled;

    #[async_trait::async_trait(?Send)]
    impl Tool for Labelled {
        fn spec(&self) -> &ToolSpec {
            static SPEC: std::sync::OnceLock<ToolSpec> = std::sync::OnceLock::new();
            SPEC.get_or_init(|| ToolSpec {
                name: ToolName::new("read_file").expect("a tool name"),
                description: "Reads a file".to_owned(),
                input_schema: serde_json::json!({"type": "object"}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            })
        }

        async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
            unreachable!("a title never runs the tool")
        }

        fn presentation(&self) -> CallPresentation {
            CallPresentation::new(ToolActivityKind::Read).labelled("Reading", "Read")
        }
    }

    let registry = Registry::new().with(Arc::new(Labelled)).expect("one tool registers");
    let call = ToolCall::local(
        ToolCallId::new("r-call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        "{}".to_owned(),
    );
    assert_eq!(describe_tool_title(&registry, &call), "Reading");
}

#[test]
fn exactly_the_three_bookkeeping_tools_are_flagged_internal() {
    assert!(is_internal_tool_name("capability_search"));
    assert!(is_internal_tool_name("mcp_select_tool"));
    assert!(is_internal_tool_name("read_tool_result"));
    assert!(!is_internal_tool_name("read_file"));
    assert!(!is_internal_tool_name("mcp_mini_browser_eval"));
}

#[test]
fn describe_tool_call_flags_internal_discovery_and_names_mcp_identity() {
    let registry = Registry::new();
    let search = ToolCall::local(
        ToolCallId::new("a").expect("a call id"),
        ToolName::new("capability_search").expect("a tool name"),
        "{}".to_owned(),
    );
    let (_, meta) = describe_tool_call(&registry, &search, None);
    assert!(meta.internal);
    assert!(meta.mcp.is_none());

    let untitled = ToolCall::local(
        ToolCallId::new("d").expect("a call id"),
        ToolName::new("mcp_mini_browser_eval").expect("a tool name"),
        "{}".to_owned(),
    );
    let identity = ToolIdentity {
        server: "mini".to_owned(),
        tool: "browser_eval".to_owned(),
        title: None,
    };
    let (title, meta) = describe_tool_call(&registry, &untitled, Some(&identity));
    assert_eq!("browser_eval", title);
    assert!(!meta.internal);
    assert_eq!("mini", meta.mcp.as_ref().expect("an mcp identity").server);

    let titled_identity = ToolIdentity {
        server: "mini".to_owned(),
        tool: "browser_eval".to_owned(),
        title: Some("Evaluate JavaScript".to_owned()),
    };
    let (title, meta) = describe_tool_call(&registry, &untitled, Some(&titled_identity));
    assert_eq!("Evaluate JavaScript", title);
    assert!(!meta.internal);
}
