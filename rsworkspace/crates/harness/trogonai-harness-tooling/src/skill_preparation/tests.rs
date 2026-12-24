use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

struct StubPreparer {
    handles_skill: bool,
    preparation: Result<SkillCallPreparation, PrepareSkillCallError>,
}

#[async_trait(?Send)]
impl SkillCallPreparer for StubPreparer {
    fn handles(&self, name: &ToolName) -> bool {
        self.handles_skill && name.as_str() == "skill"
    }

    async fn prepare(
        &self,
        _context: &ToolContext,
        _call: &ToolCall,
        _locations: Option<SkillLocations<'_>>,
    ) -> Result<SkillCallPreparation, PrepareSkillCallError> {
        match &self.preparation {
            Ok(value) => Ok(value.clone()),
            Err(PrepareSkillCallError::Cancelled) => Err(PrepareSkillCallError::Cancelled),
            Err(PrepareSkillCallError::UnsupportedTool) => Err(PrepareSkillCallError::UnsupportedTool),
        }
    }
}

fn skill_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("valid call id"),
        ToolName::new("skill").expect("valid tool name"),
        r#"{"name":"workflow"}"#.to_owned(),
    )
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: trogonai_harness_types::SessionId::new("r-session").expect("valid session id"),
        call_id: ToolCallId::new("q-call").expect("valid call id"),
        mode: trogonai_harness_contracts::PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

#[test]
fn unsupported_tools_are_refused_before_the_preparer_runs() {
    let registry = Registry::new();
    let preparer = StubPreparer {
        handles_skill: true,
        preparation: Ok(SkillCallPreparation::Selected(PreparedSkillBinding {
            skill_name: "workflow".to_owned(),
            skill_path: PathBuf::from("/skills/workflow/SKILL.md"),
            diagnostics: Vec::new(),
        })),
    };

    let error = futures_executor::block_on(prepare_skill_call(
        &registry,
        &preparer,
        &context(),
        &skill_call(),
        None,
    ))
    .expect_err("an unregistered tool is unsupported");

    assert_eq!(error, PrepareSkillCallError::UnsupportedTool);
}

#[test]
fn optional_preparation_skips_tools_without_a_preparer_hook() {
    let registry = Registry::new();
    let preparation = futures_executor::block_on(prepare_skill_call_if_supported(
        &registry,
        None,
        &context(),
        &skill_call(),
        None,
    ))
    .expect("missing preparer is not an error");

    assert!(preparation.is_none());
}

#[test]
fn skill_catalog_notices_are_collected_in_contract_order() {
    struct StubCatalog;
    impl BuiltSkillCatalog for StubCatalog {
        fn notices(&self) -> SkillCatalogNotices {
            SkillCatalogNotices {
                notice: Some("catalog".to_owned()),
                diagnostic_notice: Some("diag".to_owned()),
            }
        }
        fn catalog(&self) -> PreparedSkillCatalog {
            PreparedSkillCatalog {
                namespace: 7,
                roots: vec![PathBuf::from("/skills")],
            }
        }
    }

    assert!(!should_build_skill_catalog(0, 0));
    assert!(should_build_skill_catalog(1, 0));

    let (section, notices) = prepare_skill_catalog(1, 0, || StubCatalog);
    assert_eq!(section.catalog().namespace, 7);
    assert_eq!(notices, vec!["catalog".to_owned(), "diag".to_owned()]);
    assert_eq!(
        PreparedSkills {
            catalog: Some(section.catalog()),
        }
        .catalog
        .expect("catalog")
        .locations()
        .namespace,
        7
    );
}

#[test]
fn preparation_failures_carry_context_notices_in_order() {
    let result = skill_preparation_failure(SkillPreparationFailure {
        model_output: "missing".to_owned(),
        notice: Some("loaded".to_owned()),
        diagnostic_notice: Some("malformed".to_owned()),
    });

    assert_eq!(result.model_output, "missing");
    assert_eq!(
        result.context_notices,
        vec!["loaded".to_owned(), "malformed".to_owned()]
    );
}
