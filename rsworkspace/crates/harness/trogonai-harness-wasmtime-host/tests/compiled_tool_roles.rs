//! Shared compiled tool code retains no session workspace or invocation authority.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use support::required_component;
use trogonai_harness_host::CancelToken;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::{
    RichContent, ToolCall, ToolError, ToolResult,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types::HostReplayPolicy;
use trogonai_harness_wasmtime_host::{
    CompiledToolRoles, HostToolCallContext, NativeToolRoles, ResourceBudget, ToolComponentPath,
};

fn admit(compiled: &Arc<CompiledToolRoles>, workspace: &Path) -> anyhow::Result<NativeToolRoles> {
    NativeToolRoles::from_compiled_admitted(compiled.clone(), Some(workspace), None, None, None, None)
}

fn context() -> HostToolCallContext {
    HostToolCallContext {
        cancel: CancelToken::new(),
        deadline: Some(Duration::from_secs(10)),
        max_result_bytes: 1024,
    }
}

fn read(session: &str, id: &str, path: &str) -> ToolCall {
    let input_json = serde_json::json!({ "path": path }).to_string();
    ToolCall {
        session_id: session.to_owned(),
        turn_id: 1,
        id: id.to_owned(),
        name: "read_file".to_owned(),
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        input_json,
        workspace_ids: vec!["untrusted-workspace".to_owned()],
        max_result_bytes: 1024,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

fn assert_marker(result: &ToolResult, expected: &str, forbidden: &str) {
    assert!(!result.is_error);
    let text: String = result
        .content
        .iter()
        .filter_map(|content| match content {
            RichContent::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(text.contains(expected), "read must contain its workspace marker");
    assert!(
        !text.contains(forbidden),
        "read must not contain another workspace marker"
    );
    assert_eq!(result.read.as_ref().expect("read evidence").path, "control.txt");
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn shared_code_survives_artifact_removal_with_independent_session_authority() -> anyhow::Result<()> {
    let temporary = tempfile::tempdir()?;
    let first_root = temporary.path().join("first");
    let second_root = temporary.path().join("second");
    std::fs::create_dir(&first_root)?;
    std::fs::create_dir(&second_root)?;
    let first_marker = "shared-code-first-workspace";
    let second_marker = "shared-code-second-workspace";
    std::fs::write(first_root.join("control.txt"), first_marker)?;
    std::fs::write(second_root.join("control.txt"), second_marker)?;
    let artifact = required_component("trogonai-workspace-read-tool.wasm").expect("component required");
    let copied_artifact = temporary.path().join("read-role.wasm");
    std::fs::copy(artifact, &copied_artifact)?;
    let compiled = Arc::new(CompiledToolRoles::load(&[ToolComponentPath::new(&copied_artifact)?]).await?);
    std::fs::remove_file(&copied_artifact)?;
    assert!(!copied_artifact.exists());

    let first = admit(&compiled, &first_root)?;
    let second = admit(&compiled, &second_root)?;
    assert!(
        first.serves("read_file") && second.serves("read_file"),
        "compiled read_file must survive artifact removal and independent admission"
    );

    let first_read = first
        .call(read("first-session", "first-read", "control.txt"), context())
        .await
        .expect("first workspace read");
    assert_marker(&first_read, first_marker, second_marker);
    let second_read = second
        .call(read("second-session", "second-read", "control.txt"), context())
        .await
        .expect("second workspace read");
    assert_marker(&second_read, second_marker, first_marker);
    assert_eq!(
        first
            .call(read("first-session", "escape", "../second/control.txt"), context(),)
            .await
            .expect_err("a shared code handle cannot grant another workspace"),
        ToolError::Denied
    );
    assert!(
        NativeToolRoles::from_compiled_admitted(compiled.clone(), None, None, None, None, None,).is_err(),
        "read code must still require an independent workspace admission"
    );

    let bounded = admit(&compiled, &first_root)?.with_budget(ResourceBudget {
        memory_bytes: 0,
        ..ResourceBudget::default()
    });
    assert_eq!(
        bounded
            .call(read("first-session", "bounded", "control.txt"), context())
            .await
            .expect_err("the independently admitted view must enforce its memory budget"),
        ToolError::Failed
    );
    let cancelled = context();
    cancelled.cancel.cancel();
    assert_eq!(
        first
            .call(read("first-session", "cancelled", "control.txt"), cancelled)
            .await
            .expect_err("the cancelled invocation must be refused"),
        ToolError::Cancelled
    );
    drop(first);
    drop(bounded);
    drop(compiled);

    let retained_read = second
        .call(read("second-session", "retained", "control.txt"), context())
        .await
        .expect("retained workspace read");
    assert_marker(&retained_read, second_marker, first_marker);
    Ok(())
}
