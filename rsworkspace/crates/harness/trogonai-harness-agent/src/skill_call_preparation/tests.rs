use std::sync::Arc;

use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_skills::CallPreparation;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;
use crate::tool_contracts::ToolExecutionStatus;

struct Preparer;

#[async_trait(?Send)]
impl SkillCallPreparer for Preparer {
    async fn prepare_skill_call(
        &self,
        _call: &ToolCall,
        _locations: Option<&SkillLocations<'_>>,
    ) -> Result<CallPreparation, SkillPrepareError> {
        Ok(CallPreparation::Failure(ExecuteOutput {
            model_output: "missing catalog".to_owned(),
            notice: Some("skill notice".to_owned()),
            ..ExecuteOutput::default()
        }))
    }
}

fn skill_tool() -> Arc<dyn Tool> {
    struct Fixture {
        spec: ToolSpec,
    }
    #[async_trait::async_trait(?Send)]
    impl Tool for Fixture {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }
        async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
            Ok(ToolOutcome::text("ok"))
        }
    }
    Arc::new(Fixture {
        spec: ToolSpec {
            name: ToolName::new("skill").expect("name"),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::CommandCwd,
            permission_category: None,
        },
    })
}

#[test]
fn skill_preparation_failure_carries_notices_in_order() {
    let result = skill_preparation_failure(ExecuteOutput {
        model_output: "failed".to_owned(),
        notice: Some("first".to_owned()),
        diagnostic_notice: Some("second".to_owned()),
        ..ExecuteOutput::default()
    });
    assert_eq!(result.model_output, "failed");
    assert_eq!(result.context_notices, vec!["first", "second"]);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
}

#[test]
fn prepare_skill_call_delegates_only_for_registered_skill_tools() {
    let mut registry = Registry::new();
    registry.register(skill_tool()).expect("register");
    let call = ToolCall::local(
        ToolCallId::new("skill-1").expect("id"),
        ToolName::new("skill").expect("name"),
        r#"{"location":"/skills/demo/SKILL.md"}"#.to_owned(),
    );
    let prepared =
        futures_executor::block_on(prepare_skill_call(&registry, Some(&Preparer), &call, None)).expect("prepare");
    assert!(matches!(prepared, Some(CallPreparation::Failure(_))));
}
