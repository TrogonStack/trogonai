use async_trait::async_trait;
use trogonai_harness_contracts::{
    HostToolConcurrency, HostToolExecutionPolicy, PermissionTarget, ToolContext, ToolError, ToolOutcome,
};
use trogonai_harness_types::ToolName;

use super::*;
use serde_json::json;

struct Declared {
    spec: ToolSpec,
    policy: Option<HostToolExecutionPolicy>,
}

#[async_trait(?Send)]
impl Tool for Declared {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn host_execution_policy(&self) -> Option<HostToolExecutionPolicy> {
        self.policy
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

fn declaring(policy: Option<(HostToolEffect, HostToolReplayPolicy)>) -> Declared {
    Declared {
        spec: ToolSpec {
            name: ToolName::new("read_file").expect("a usable tool name"),
            description: String::new(),
            input_schema: serde_json::json!({}),
            permission_target: PermissionTarget::ToolName,
            risk: ToolRisk::ReadOnly,
            permission_category: None,
        },
        policy: policy.map(|(effect, replay)| {
            HostToolExecutionPolicy::new(effect, HostToolConcurrency::Serial, replay).expect("a serial policy is valid")
        }),
    }
}

#[test]
fn a_read_may_be_repeated_only_when_the_tool_declares_repeating_it_safe() {
    assert!(replays_reads_safely(&declaring(None)));
    assert!(replays_reads_safely(&declaring(Some((
        HostToolEffect::ReadOnly,
        HostToolReplayPolicy::Idempotent
    )))));
    for (effect, replay) in [
        (HostToolEffect::ReadOnly, HostToolReplayPolicy::Never),
        (HostToolEffect::Unknown, HostToolReplayPolicy::Idempotent),
        (HostToolEffect::Write, HostToolReplayPolicy::Idempotent),
    ] {
        assert!(
            !replays_reads_safely(&declaring(Some((effect, replay)))),
            "{effect:?} {replay:?}"
        );
    }
}

#[test]
fn the_typed_text_part_keeps_the_bytes_of_the_json_macro() {
    let text = "line\n\"quoted\" \u{e9}";
    let typed = serde_json::to_string(&[TextPart { kind: "text", text }]).unwrap();
    assert_eq!(
        typed,
        serde_json::to_string(&[json!({"type":"text", "text": text})]).unwrap()
    );
}
