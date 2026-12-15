//! The `headless` world's permission mode and run rules, judged against the
//! real write tool component and a workspace on disk.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
#[allow(dead_code)]
#[path = "support/wasm_restart_disk.rs"]
mod restart_disk;
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use restart_disk::Disk;
use serde_json::Value;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_permissions::PermissionRule;
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName};
use trogonai_harness_wasmtime_host::headless::{
    HeadlessExit, HeadlessRun, OutputFormat, options, run_headless, saved_permission_mode,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeToolRoles, ToolComponentPath,
};

const MODEL: &str = "rust/test1";
const ORIGINAL: &str = "original\n";
const REPLACED: &str = "replaced\n";
const FILES: [&str; 4] = [
    "protected/allowed.txt",
    "protected/denied.txt",
    "third.txt",
    "fourth.txt",
];

/// Asks to replace every file in [`FILES`], then answers in text, counting
/// the turns it was asked for.
struct Provider(Arc<AtomicUsize>);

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
        // Auto mode asks this provider to review a call; a cautious verdict
        // leaves it for the person, which headless is not.
        if support::automatic_review::is_review(&request) {
            return Ok(support::automatic_review::cautious_verdict());
        }
        let completion = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            ProviderCompletion {
                tool_calls: FILES
                    .iter()
                    .enumerate()
                    .map(|(index, path)| {
                        ToolCall::local(
                            ToolCallId::new(format!("write-{index}")).expect("call id"),
                            ToolName::new("write_file").expect("tool name"),
                            serde_json::json!({"path": path, "content": REPLACED}).to_string(),
                        )
                    })
                    .collect(),
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }
        } else {
            ProviderCompletion {
                content: Some("done".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }
        };
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }
}

/// How one run over [`FILES`] ended.
struct Ran {
    exit: HeadlessExit,
    result: Value,
    /// Each file's contents afterwards, in [`FILES`] order.
    contents: Vec<String>,
    /// The turns the provider was asked for.
    requests: usize,
}

impl Ran {
    /// Each call's status, in [`FILES`] order.
    fn statuses(&self) -> Vec<&str> {
        self.result["tool_calls"]
            .as_array()
            .expect("tool calls")
            .iter()
            .map(|call| call["status"].as_str().unwrap_or_default())
            .collect()
    }
}

/// Runs the four writes under `rules`, with `mode` saved in the host's
/// configuration store the way a native profile saves it.
async fn write_all(mode: PermissionMode, rules: &[PermissionRule]) -> anyhow::Result<Ran> {
    let disk = Disk::new()?;
    std::fs::create_dir_all(disk.workspace.join("protected"))?;
    for path in FILES {
        std::fs::write(disk.workspace.join(path), ORIGINAL)?;
    }
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(disk.info())
        .with_tool_roles(Arc::new(
            NativeToolRoles::load(
                &[ToolComponentPath::new(
                    support::required_component("trogonai-write-tool.wasm").expect("write component required"),
                )?],
                Some(&disk.workspace),
            )
            .await?,
        ));
    capabilities.check_tool_roles()?;
    let requests = Arc::new(AtomicUsize::new(0));
    let state = HostState::native(
        HostStores::in_memory().with_sessions(disk.backend().await?),
        capabilities,
    )
    .with_store_scope(disk.scope())
    .with_provider_service(support::host_provider_service(Arc::new(Provider(Arc::clone(
        &requests,
    )))));
    let saved = match mode {
        PermissionMode::Yolo => "full-access",
        mode => mode.label(),
    };
    state
        .config_set("mode".to_owned(), saved.as_bytes().to_vec())
        .await
        .map_err(|error| anyhow::anyhow!("save mode: {error:?}"))?;
    let (configuration, model) =
        options::session_configuration(Some(format!(r#"{{"defaultModel":"{MODEL}"}}"#).as_bytes()), rules)
            .expect("configuration");
    let saved = saved_permission_mode(&state).await.expect("the saved mode reads back");
    assert_eq!(saved, mode);
    let run = HeadlessRun {
        output: OutputFormat::Json,
        configuration: Some(options::with_permission_mode(configuration, saved)),
        model,
        prompt: "replace the files".to_owned(),
        max_duration: None,
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let exit = tokio::time::timeout(
        Duration::from_secs(180),
        run_headless(
            support::required_component("trogonai-embed.wasm").expect("embed component required"),
            state,
            run,
            &mut stdout,
            &mut stderr,
            std::future::pending(),
        ),
    )
    .await?;
    let contents = FILES
        .iter()
        .map(|path| std::fs::read_to_string(disk.workspace.join(path)))
        .collect::<Result<_, _>>()?;
    Ok(Ran {
        exit,
        result: serde_json::from_slice(&stdout)?,
        contents,
        requests: requests.load(Ordering::SeqCst),
    })
}

fn edit(pattern: &str, action: PermissionAction) -> PermissionRule {
    PermissionRule::new("edit", pattern, action)
}

/// A directory allowed with one file in it denied, a file allowed then
/// denied, and a file no rule mentions.
///
/// The allow names the directory because the gate judges a write by
/// everything reaching its path touches, not by the file alone.
fn mixed_rules() -> Vec<PermissionRule> {
    vec![
        edit("protected/**", PermissionAction::Allow),
        edit("protected/denied.txt", PermissionAction::Deny),
        edit("third.txt", PermissionAction::Allow),
        edit("third.txt", PermissionAction::Deny),
    ]
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-write-tool.wasm"
)]
#[tokio::test]
async fn an_ask_profile_writes_only_what_the_last_matching_rule_allows() -> anyhow::Result<()> {
    let ran = write_all(PermissionMode::Ask, &mixed_rules()).await?;
    assert_eq!(ran.exit, HeadlessExit::Success, "{}", ran.result);
    assert_eq!(ran.contents, [REPLACED, ORIGINAL, ORIGINAL, ORIGINAL], "{}", ran.result);
    assert_eq!(ran.statuses(), ["success", "error", "error", "error"]);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-write-tool.wasm"
)]
#[tokio::test]
async fn an_ask_profile_refuses_a_write_no_rule_speaks_for() -> anyhow::Result<()> {
    let ran = write_all(PermissionMode::Ask, &[]).await?;
    assert_eq!(ran.exit, HeadlessExit::Success, "{}", ran.result);
    assert_eq!(ran.contents, [ORIGINAL; 4], "{}", ran.result);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-write-tool.wasm"
)]
#[tokio::test]
async fn a_deny_rule_holds_in_an_auto_profile() -> anyhow::Result<()> {
    let ran = write_all(PermissionMode::Auto, &mixed_rules()).await?;
    assert_eq!(ran.exit, HeadlessExit::Success, "{}", ran.result);
    assert_eq!(ran.contents[..3], [REPLACED, ORIGINAL, ORIGINAL], "{}", ran.result);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-write-tool.wasm"
)]
#[tokio::test]
async fn a_deny_rule_given_to_a_full_access_profile_exits_2_before_the_model_is_called() -> anyhow::Result<()> {
    let ran = write_all(PermissionMode::Yolo, &[edit("third.txt", PermissionAction::Deny)]).await?;
    assert_eq!(ran.exit, HeadlessExit::Usage, "{}", ran.result);
    assert_eq!(ran.requests, 0, "a refused run never reaches the model");
    assert_eq!(ran.contents, [ORIGINAL; 4]);
    assert_eq!(ran.result["exit_code"], 2, "{}", ran.result);
    assert!(
        ran.result["error_message"]
            .as_str()
            .is_some_and(|message| message.contains("DenyRuleIgnoredInFullAccess")),
        "{}",
        ran.result
    );
    Ok(())
}

/// Full access applies no rule, so an allow there changes nothing and the
/// run goes ahead.
#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-embed.wasm and trogonai-write-tool.wasm"
)]
#[tokio::test]
async fn an_allow_rule_given_to_a_full_access_profile_still_runs() -> anyhow::Result<()> {
    let ran = write_all(PermissionMode::Yolo, &[edit("third.txt", PermissionAction::Allow)]).await?;
    assert_eq!(ran.exit, HeadlessExit::Success, "{}", ran.result);
    assert_eq!(ran.contents, [REPLACED; 4], "{}", ran.result);
    Ok(())
}
