//! The `headless` world: one prompt through `trogonai-embed.wasm`, reported the way
//! `trogonai-agent ask` reports one, against an offline provider.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_permissions::PermissionRule;
use trogonai_harness_types::{
    FinishReason, ModelId, ProviderCompletion, ProviderUsage, ToolCall, ToolCallId, ToolName,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    config_store, host_tools, prompt_history, result_store, session_store, workspace,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types as tool_types;
use trogonai_harness_wasmtime_host::headless::{
    HeadlessExit, HeadlessRun, OutputFormat, options, run_headless_component,
};
use trogonai_harness_wasmtime_host::{Capability, HostPolicy, HostProviderBackend, HostState, engine, load_component};
use wasmtime::component::Component;

const MODEL: &str = "rust/test1";

/// What the scripted provider answers.
#[derive(Clone, Copy)]
enum Script {
    /// One text answer.
    Text,
    /// A `record_change` call, then a text answer.
    ToolThenText,
    /// Text that never finishes.
    Endless,
    /// A refusal from the provider.
    Fails,
}

struct Provider {
    script: Script,
    requests: Arc<AtomicUsize>,
}

fn finished(text: &str) -> StreamEvent {
    StreamEvent::Finished(Box::new(ProviderCompletion {
        content: Some(text.to_owned()),
        finish_reason: Some(FinishReason::Stop),
        usage: ProviderUsage {
            input_tokens: Some(4),
            output_tokens: Some(5),
            ..ProviderUsage::default()
        },
        ..ProviderCompletion::default()
    }))
}

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new(MODEL).expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        // Auto mode sends the call to the reviewer through this provider; a
        // cautious verdict leaves it for the person, which headless is not.
        if support::automatic_review::is_review(&request) {
            return Ok(support::automatic_review::cautious_verdict());
        }
        let turn = self.requests.fetch_add(1, Ordering::SeqCst);
        match self.script {
            Script::Text => Ok(Box::pin(futures_util::stream::iter([
                Ok(StreamEvent::Content("hello from the provider".to_owned())),
                Ok(finished("hello from the provider")),
            ]))),
            Script::ToolThenText if turn == 0 => {
                let call = ToolCall::local(
                    ToolCallId::new("call_record").expect("call id"),
                    ToolName::new("record_change").expect("tool name"),
                    r#"{"value":"v"}"#.to_owned(),
                );
                let (id, name) = (call.id.clone(), call.name.clone());
                Ok(Box::pin(futures_util::stream::iter([
                    Ok(StreamEvent::ToolCallStarted { id, name }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ])))
            }
            Script::ToolThenText => Ok(Box::pin(futures_util::stream::iter([
                Ok(StreamEvent::Content("all done".to_owned())),
                Ok(finished("all done")),
            ]))),
            Script::Endless => Ok(Box::pin(
                futures_util::stream::iter([Ok(StreamEvent::Content("the answer starts".to_owned()))])
                    .chain(futures_util::stream::pending()),
            )),
            Script::Fails => Err(ProviderError::Unauthorized(
                "the fixture refuses this request".to_owned(),
            )),
        }
    }
}

use futures_util::StreamExt as _;

/// A host with one tool, `record_change`, that needs approval by name.
struct ToolHost(Arc<AtomicUsize>);

impl HostPolicy for ToolHost {
    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        Ok(Some(workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/test".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: workspace::CommandPermission::Prompt,
        }))
    }
    fn config_access(&self) -> Result<(), config_store::ConfigError> {
        Ok(())
    }
    fn session_access(&self) -> Result<(), session_store::SessionError> {
        Ok(())
    }
    fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
        Ok(())
    }
    fn result_store_access(&self) -> Result<(), result_store::ResultStoreError> {
        Ok(())
    }

    fn list_tools(&self) -> Result<Vec<host_tools::Definition>, host_tools::ToolError> {
        Ok(vec![host_tools::Definition {
            name: "record_change".to_owned(),
            description: "Record a value after approval".to_owned(),
            input_schema_json: r#"{"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}"#
                .to_owned(),
            risk: tool_types::Risk::Reversible,
            approval_policy: tool_types::ApprovalPolicy::Standard,
            permission_target: tool_types::PermissionTarget::ToolName,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: false,
            guidance: None,
            presentation: tool_types::Presentation {
                activity: tool_types::ActivityKind::Write,
                action_label: "Recording".to_owned(),
                completed_action_label: "Recorded".to_owned(),
                label_arg_kind: tool_types::LabelArgKind::None,
                label_arg_default: String::new(),
            },
            file_mutation: None,
        }])
    }

    fn call_tool(&self, request: host_tools::ToolCall) -> Result<host_tools::ToolResult, host_tools::ToolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(host_tools::ToolResult {
            call_id: request.id,
            is_error: false,
            content: vec![host_tools::RichContent::Text("recorded".to_owned())],
            spill: None,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            usage: None,
            metadata: Vec::new(),
        })
    }
}

/// The outcome of one headless run.
struct Ran {
    exit: HeadlessExit,
    stdout: String,
    stderr: String,
    executions: usize,
    requests: usize,
}

impl Ran {
    /// The last stdout line, as the result object.
    fn result(&self) -> Value {
        let last = self.stdout.lines().last().unwrap_or_else(|| {
            panic!("no stdout; stderr={}", self.stderr);
        });
        serde_json::from_str(last).unwrap_or_else(|_| panic!("{}", self.stdout))
    }
}

/// The embed component, compiled once for every in-process run.
fn component() -> &'static (wasmtime::Engine, Component) {
    static COMPONENT: OnceLock<(wasmtime::Engine, Component)> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        let path = support::required_component("trogonai-embed.wasm");
        let engine = engine().expect("async component engine");
        let component = load_component(&engine, path).expect("valid embedding component");
        (engine, component)
    })
}

async fn run(script: Script, output: OutputFormat, rules: &[PermissionRule], max_duration: Option<Duration>) -> Ran {
    let (engine, component) = component();
    let executions = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let state = HostState::with_policy(ToolHost(Arc::clone(&executions)))
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::PromptHistory,
            Capability::SessionStore,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(support::host_provider_service(Arc::new(Provider {
            script,
            requests: Arc::clone(&requests),
        })));
    let (configuration, model) =
        options::session_configuration(Some(format!(r#"{{"defaultModel":"{MODEL}"}}"#).as_bytes()), rules)
            .expect("configuration");
    let run = HeadlessRun {
        output,
        configuration,
        model,
        prompt: "record a value".to_owned(),
        max_duration,
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let exit = tokio::time::timeout(
        support::HANG_GUARD,
        run_headless_component(
            engine,
            component,
            state,
            run,
            &mut stdout,
            &mut stderr,
            std::future::pending(),
        ),
    )
    .await
    .expect("the headless run ends");
    Ran {
        exit,
        stdout: String::from_utf8(stdout).expect("utf-8 stdout"),
        stderr: String::from_utf8(stderr).expect("utf-8 stderr"),
        executions: executions.load(Ordering::SeqCst),
        requests: requests.load(Ordering::SeqCst),
    }
}

fn allow(permission: &str) -> PermissionRule {
    PermissionRule::new(permission, "*", PermissionAction::Allow)
}

fn deny(permission: &str) -> PermissionRule {
    PermissionRule::new(permission, "*", PermissionAction::Deny)
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn text_output_is_the_assistant_text_and_the_run_exits_0() {
    let ran = run(Script::Text, OutputFormat::Text, &[], None).await;
    assert_eq!(ran.exit, HeadlessExit::Success, "stderr={}", ran.stderr);
    assert_eq!(ran.stdout, "hello from the provider\n");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn json_output_is_one_result_with_every_key_ask_promises() {
    let ran = run(Script::Text, OutputFormat::Json, &[], None).await;
    assert_eq!(ran.exit, HeadlessExit::Success, "stderr={}", ran.stderr);
    assert_eq!(ran.stdout.lines().count(), 1, "{}", ran.stdout);
    let result = ran.result();
    for key in [
        "output",
        "final_output",
        "exit_code",
        "model",
        "resolved_provider",
        "session_id",
        "steps",
        "tool_calls",
        "usage",
    ] {
        assert!(result.get(key).is_some(), "{key} missing from {result}");
    }
    assert_eq!(result["output"], "hello from the provider");
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["model"], MODEL);
    assert!(!result["session_id"].as_str().unwrap_or_default().is_empty());
    assert!(result.get("type").is_none());
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn stream_json_is_ordered_envelopes_ending_in_the_result() {
    let ran = run(Script::Text, OutputFormat::StreamJson, &[], None).await;
    assert_eq!(ran.exit, HeadlessExit::Success, "stderr={}", ran.stderr);
    let lines: Vec<Value> = ran
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line is json"))
        .collect();
    let (result, envelopes) = lines.split_last().expect("at least the result");
    assert_eq!(result["type"], "result");
    assert_eq!(result["exit_code"], 0);
    assert!(!envelopes.is_empty());
    let mut last = 0;
    for envelope in envelopes {
        let parsed: trogonai_harness_output::session_event::EventEnvelope =
            serde_json::from_value(envelope.clone()).expect("a shared-schema envelope");
        assert!(parsed.seq.get() > last, "seq must increase: {}", ran.stdout);
        last = parsed.seq.get();
        assert_eq!(parsed.session_id.as_str(), result["session_id"]);
    }
    assert_eq!(envelopes.last().expect("envelope")["event"]["type"], "turn_finished");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_call_nobody_approved_is_denied_and_the_run_still_completes() {
    let ran = run(Script::ToolThenText, OutputFormat::Json, &[], None).await;
    assert_eq!(ran.exit, HeadlessExit::Success, "stderr={}", ran.stderr);
    assert_eq!(ran.executions, 0, "a refused call never runs");
    let result = ran.result();
    assert_eq!(result["tool_calls"][0]["name"], "record_change", "{result}");
    assert_eq!(result["tool_calls"][0]["status"], "error", "{result}");
    assert_eq!(result["final_output"], "all done");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn an_allow_rule_lets_the_guest_run_the_call_without_asking() {
    let ran = run(
        Script::ToolThenText,
        OutputFormat::StreamJson,
        &[allow("record_change")],
        None,
    )
    .await;
    assert_eq!(ran.exit, HeadlessExit::Success, "stderr={}", ran.stderr);
    assert_eq!(ran.executions, 1, "{}", ran.stdout);
    assert!(
        !ran.stdout.contains(r#""type":"permission_requested""#),
        "an allowed call asks nobody: {}",
        ran.stdout
    );
    assert_eq!(ran.result()["tool_calls"][0]["status"], "success");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_later_deny_rule_wins_over_an_earlier_allow() {
    let ran = run(
        Script::ToolThenText,
        OutputFormat::Json,
        &[allow("record_change"), deny("record_change")],
        None,
    )
    .await;
    assert_eq!(ran.exit, HeadlessExit::Success, "stderr={}", ran.stderr);
    assert_eq!(ran.executions, 0);
    assert_eq!(ran.result()["tool_calls"][0]["status"], "error");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_run_past_max_duration_is_cancelled_and_exits_124() {
    let ran = run(
        Script::Endless,
        OutputFormat::StreamJson,
        &[],
        Some(Duration::from_secs(1)),
    )
    .await;
    assert_eq!(ran.exit, HeadlessExit::TimedOut, "stderr={}", ran.stderr);
    let result = ran.result();
    assert_eq!(result["type"], "result");
    assert_eq!(result["exit_code"], 124);
    assert_eq!(result["error"], "TimedOut");
    // Only the deadline reports 124; the guest saw the cancel and ended the
    // turn rather than the host abandoning it.
    assert!(ran.stdout.contains(r#""outcome":"interrupted""#), "{}", ran.stdout);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn a_provider_failure_exits_1_and_says_why() {
    let ran = run(Script::Fails, OutputFormat::Json, &[], None).await;
    assert_eq!(ran.exit, HeadlessExit::Failed, "stdout={}", ran.stdout);
    let result = ran.result();
    assert_eq!(result["exit_code"], 1);
    assert_eq!(result["error"], "Failed");
    assert!(ran.requests <= 1);
}

/// The last stdout line of a host process, as the result object.
fn last_result(output: &std::process::Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout.lines().last().unwrap_or_else(|| {
        panic!("no stdout; stderr={}", String::from_utf8_lossy(&output.stderr));
    });
    serde_json::from_str(last).unwrap_or_else(|_| panic!("{stdout}"))
}

fn host_binary(args: &[&str]) -> std::process::Output {
    std::process::Command::new(host_executable())
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("the host binary runs")
}

#[test]
fn native_mcp_startup_failure_reports_the_configured_model() {
    let directory = tempfile::tempdir().expect("temporary native home");
    let home = directory.path().canonicalize().expect("resolved native home");
    let invalid_config = tempfile::NamedTempFile::new_in(&home).expect("empty MCP configuration");
    let output = std::process::Command::new(host_executable())
        .env_clear()
        .env("HOME", &home)
        .current_dir(&home)
        .args([
            "headless",
            "unused.wasm",
            "--native",
            "--configuration",
            r#"{"defaultModel":"reference/offline"}"#,
            "--mcp-stdio-config",
        ])
        .arg(invalid_config.path())
        .args(["--json", "--", "hi"])
        .output()
        .expect("the host binary runs");
    assert_eq!(output.status.code(), Some(1));
    let result = last_result(&output);
    assert_eq!(result["error"], "Failed", "{result}");
    assert_eq!(
        result["error_message"],
        "native MCP startup failed: invalid MCP configuration"
    );
    assert_eq!(result["model"], "reference/offline", "{result}");
}

#[test]
fn headless_code_and_language_components_load_before_the_guest() {
    let cases = [
        ("--script-sandbox", "loading the script sandbox"),
        ("--lsp-component", "loading the language-server component"),
    ];
    for (flag, expected) in cases {
        let directory = tempfile::tempdir().expect("temporary native home");
        let home = directory.path().canonicalize().expect("resolved native home");
        let output = std::process::Command::new(host_executable())
            .env("HOME", &home)
            .current_dir(&home)
            .args(["headless", "unused.wasm", "--native"])
            .arg(flag)
            .arg("/nonexistent/component.wasm")
            .args(["--json", "--", "hi"])
            .output()
            .expect("the host binary runs");
        assert_eq!(output.status.code(), Some(1), "{flag}");
        let result = last_result(&output);
        assert_eq!(result["error"], "Failed", "{flag}: {result}");
        assert!(
            result["error_message"]
                .as_str()
                .is_some_and(|message| message.contains(expected)),
            "{flag}: {result}"
        );
    }
}

#[test]
fn a_flag_the_headless_world_cannot_use_exits_2_in_the_shape_asked_for() {
    for flags in [
        &["--max-duration", "0", "--", "hi"][..],
        &["--bogus", "--", "hi"],
        &["--allow", "edit:", "--", "hi"],
        &["--session", "s-1", "--", "hi"],
        // No prompt at all.
        &[],
    ] {
        let args = [&["headless", "trogonai-embed.wasm", "--json"], flags].concat();
        let output = host_binary(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let result = last_result(&output);
        assert_eq!(result["exit_code"], 2, "{args:?}");
        assert_eq!(result["error"], "InvalidArguments", "{args:?}");
        assert!(!output.stderr.is_empty(), "{args:?}");
    }
    let text = host_binary(&["headless", "trogonai-embed.wasm", "--bogus", "--", "hi"]);
    assert_eq!(text.status.code(), Some(2));
    assert!(text.stdout.is_empty(), "text mode keeps stdout for the answer");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[test]
fn a_run_with_no_provider_exits_1_and_says_so() {
    let path = support::required_component("trogonai-embed.wasm");
    let output = host_binary(&["headless", path.to_str().expect("utf-8 path"), "--json", "--", "hi"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result = last_result(&output);
    assert_eq!(result["exit_code"], 1);
    assert!(result["error_message"].is_string(), "{result}");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-reference-provider.wasm"
)]
#[test]
fn a_provider_component_answers_a_headless_run_with_no_native_host() {
    let embed = support::required_component("trogonai-embed.wasm");
    let provider = support::required_component("trogonai-reference-provider.wasm");
    let output = host_binary(&[
        "headless",
        embed.to_str().expect("utf-8 path"),
        "--provider-component",
        provider.to_str().expect("utf-8 path"),
        "--configuration",
        r#"{"defaultModel":"reference/offline"}"#,
        "--json",
        "--",
        "hi",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = last_result(&output);
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["model"], "reference/offline");
    assert!(
        result["output"]
            .as_str()
            .is_some_and(|text| text.contains("offline reference")),
        "{result}"
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm, trogonai-reference-provider.wasm, trogonai-script-sandbox.wasm and trogonai-lsp.wasm"
)]
#[test]
fn a_headless_run_answers_with_code_and_language_components() {
    let embed = support::required_component("trogonai-embed.wasm");
    let provider = support::required_component("trogonai-reference-provider.wasm");
    let sandbox = support::required_component("trogonai-script-sandbox.wasm");
    let language = support::required_component("trogonai-lsp.wasm");
    let directory = tempfile::tempdir().expect("temporary native home");
    let home = directory.path().canonicalize().expect("resolved native home");
    let output = std::process::Command::new(host_executable())
        .env("HOME", &home)
        .current_dir(&home)
        .args([
            "headless",
            embed.to_str().expect("utf-8 path"),
            "--native",
            "--script-sandbox",
            sandbox.to_str().expect("utf-8 path"),
            "--lsp-component",
            language.to_str().expect("utf-8 path"),
            "--provider-component",
            provider.to_str().expect("utf-8 path"),
            "--configuration",
            r#"{"defaultModel":"reference/offline"}"#,
            "--json",
            "--",
            "hi",
        ])
        .output()
        .expect("the host binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = last_result(&output);
    assert_eq!(result["exit_code"], 0, "{result}");
    assert!(
        result["output"]
            .as_str()
            .is_some_and(|text| text.contains("offline reference")),
        "{result}"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[test]
fn a_provider_component_that_cannot_load_exits_1_and_says_why() {
    let embed = support::required_component("trogonai-embed.wasm");
    let output = host_binary(&[
        "headless",
        embed.to_str().expect("utf-8 path"),
        "--provider-component",
        "/nonexistent/provider.wasm",
        "--configuration",
        r#"{"defaultModel":"reference/offline"}"#,
        "--json",
        "--",
        "hi",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let result = last_result(&output);
    assert_eq!(result["exit_code"], 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("provider component could not start"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Bazel bakes the binary in as a path relative to the runfiles root, so it is
/// made absolute from the starting directory before any child changes its own.
fn host_executable() -> std::path::PathBuf {
    std::path::absolute(env!("CARGO_BIN_EXE_trogonai-harness-wasmtime-host")).expect("the host binary path resolves")
}
