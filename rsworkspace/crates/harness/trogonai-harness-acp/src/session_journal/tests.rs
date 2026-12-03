use super::*;
use crate::embedding::PromptImage;

#[test]
fn prompt_blocks_keep_the_wire_key_order() {
    let images = [PromptImage {
        bytes: vec![1, 2, 3],
        media_type: "image/png".to_owned(),
    }];
    let encoded = serde_json::to_string(&prompt_blocks("hello", &images)).expect("blocks serialize");

    assert_eq!(
        r#"[{"type":"text","text":"hello"},{"type":"image","data":"AQID","mimeType":"image/png"}]"#,
        encoded
    );
}

/// A tool that answers the questions [`repeats_safely`] asks.
struct Declared {
    spec: trogonai_harness_contracts::ToolSpec,
    replay: Option<trogonai_harness_contracts::HostToolReplayPolicy>,
    command_reads_only: Option<bool>,
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for Declared {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        &self.spec
    }
    fn host_execution_policy(&self) -> Option<trogonai_harness_contracts::HostToolExecutionPolicy> {
        let replay = self.replay?;
        trogonai_harness_contracts::HostToolExecutionPolicy::new(
            trogonai_harness_contracts::HostToolEffect::Write,
            trogonai_harness_contracts::HostToolConcurrency::Serial,
            replay,
        )
        .ok()
    }
    fn uses_command_authority(&self, _: &Value) -> bool {
        self.command_reads_only.is_some()
    }
    fn call_reads_only(&self, _: &Value) -> bool {
        self.command_reads_only == Some(true)
    }
    async fn call(
        &self,
        _: Value,
        _: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        unreachable!("only asked whether a call repeats safely")
    }
}

#[test]
fn a_rerun_repeats_only_a_call_known_to_be_safe_to_run_twice() {
    use trogonai_harness_contracts::HostToolReplayPolicy::{Idempotent, Never};
    let call = ToolCall::local(
        ToolCallId::new("call-1").unwrap(),
        trogonai_harness_types::ToolName::new("tool").unwrap(),
        "{}".to_owned(),
    );
    for (replay, command_reads_only, repeats) in [
        (None, None, true),
        (None, Some(true), true),
        (None, Some(false), false),
        (Some(Idempotent), None, true),
        (Some(Never), None, false),
    ] {
        let tool = Declared {
            spec: trogonai_harness_contracts::ToolSpec {
                name: trogonai_harness_types::ToolName::new("tool").unwrap(),
                description: String::new(),
                input_schema: serde_json::json!({"type": "object"}),
                risk: trogonai_harness_contracts::ToolRisk::Reversible,
                permission_target: trogonai_harness_contracts::PermissionTarget::default(),
            },
            replay,
            command_reads_only,
        };
        assert_eq!(
            repeats_safely(&tool, &call),
            repeats,
            "replay {replay:?}, command reads only {command_reads_only:?}"
        );
    }
}
