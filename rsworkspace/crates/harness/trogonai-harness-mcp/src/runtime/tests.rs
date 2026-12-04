use super::*;
use crate::access_policy::{ServerIdentity, ToolIdentity};
use crate::contract::{ConfigScope, ConfigSource};
use futures_executor::block_on;

struct FixedView(ResolvedLiveView);

#[async_trait::async_trait(?Send)]
impl LiveViewProvider for FixedView {
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
        Ok(self.0.clone())
    }
}

fn view(runtime_generation: u64, features_visible: bool) -> View {
    View {
        runtime_generation,
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        features_visible,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "files".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: vec![ToolIdentity {
            name: "mcp_fs_read".to_owned(),
            server_name: "files".to_owned(),
        }],
    }
}

fn scoped<'access>(captured: &'access View, live: &'access FixedView) -> Access<'access> {
    Access::Scoped(ScopedAccess {
        captured,
        admission_authority_generation: 3,
        live,
        action_authority_generation: 0,
    })
}

#[test]
fn an_unrestricted_caller_reaches_everything_and_a_disabled_one_reaches_nothing() {
    assert!(Access::Unrestricted.allows_feature_server(7, "anything"));
    assert!(!Access::Disabled.allows_feature_server(7, "files"));
}

#[test]
fn a_scoped_caller_reaches_only_what_the_captured_view_holds() {
    let captured = view(7, true);
    let live = FixedView(ResolvedLiveView {
        authority_generation: 3,
        view: captured.clone(),
        action_authority_generation: 0,
    });
    let access = scoped(&captured, &live);

    assert!(access.allows_feature_server(7, "files"));
    assert!(!access.allows_feature_server(7, "other"));
}

#[test]
fn a_replaced_runtime_takes_every_scoped_name_with_it() {
    let captured = view(7, true);
    let live = FixedView(ResolvedLiveView {
        authority_generation: 3,
        view: captured.clone(),
        action_authority_generation: 0,
    });
    let access = scoped(&captured, &live);

    assert!(!access.allows_feature_server(8, "files"));
}

#[test]
fn hiding_the_features_takes_the_server_out_of_feature_reach() {
    let captured = view(7, false);
    let live = FixedView(ResolvedLiveView {
        authority_generation: 3,
        view: captured.clone(),
        action_authority_generation: 0,
    });
    let access = scoped(&captured, &live);

    assert!(!access.allows_feature_server(7, "files"));
}

#[test]
fn a_tool_nobody_advertised_is_not_one_the_model_may_call() {
    let advertised = ["mcp_fs_read", "mcp_fs_list"];
    assert!(is_advertised_dynamic_tool_name(&advertised, "mcp_fs_read"));
    assert!(!is_advertised_dynamic_tool_name(&advertised, "mcp_fs_write"));
    assert!(!is_advertised_dynamic_tool_name(&[], "mcp_fs_read"));
}

#[test]
fn a_tool_the_model_skipped_selecting_is_told_how_to_select_it() {
    let output = not_selected_output("mcp_fs_read");
    assert!(output.starts_with("Dynamic MCP tool not selected for this model step: mcp_fs_read. Use mcp_search_tools"));
    assert!(output.ends_with("after its schema is advertised."));
}

#[test]
fn a_feature_request_that_names_only_its_action_still_carries_an_argument_object() {
    let request = FeatureRequest::new(FeatureAction::PromptList, "files");
    assert_eq!(request.arguments_json, "{}");
    assert_eq!(request.identity, "");
    assert!(request.context_arguments.is_empty());
    assert_eq!(FeatureAction::ResourceComplete.label(), "resource_complete");
}

#[test]
fn a_rejected_schema_still_hands_back_the_text_that_explains_it() {
    let rejected = ToolSchemaResult::Rejected(SchemaPayload {
        model_output: "not selected".to_owned(),
        notice: Some("catalog is full".to_owned()),
        binding: None,
    });
    assert_eq!(rejected.payload().model_output, "not selected");
    assert_eq!(rejected.payload().notice.as_deref(), Some("catalog is full"));
}
#[derive(Default)]
struct CountingRuntime {
    holds: Vec<&'static str>,
}

#[async_trait::async_trait(?Send)]
impl DynamicToolAdmission for CountingRuntime {
    async fn has(&self, name: &str, _access: Access<'_>) -> bool {
        self.holds.contains(&name)
    }

    async fn validate(
        &self,
        name: &str,
        arguments_json: &str,
        _access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        if !self.holds.contains(&name) {
            return Ok(ValidationResult::NotAvailable);
        }
        if arguments_json == "{}" {
            Ok(ValidationResult::Valid)
        } else {
            Ok(ValidationResult::Invalid(format!("bad arguments: {name}")))
        }
    }
}

fn availability<'runtime>(
    runtime: &'runtime CountingRuntime,
    advertised: &'runtime [&'runtime str],
    is_registered_tool: bool,
) -> DynamicToolAvailability<'runtime> {
    DynamicToolAvailability {
        is_registered_tool,
        advertised,
        runtime: RuntimeCapabilities {
            admission: Some(runtime),
            caller: None,
            catalog: None,
            access: Access::Unrestricted,
        },
    }
}

#[test]
fn a_dynamic_tool_is_available_only_when_it_is_advertised_and_the_runtime_holds_it() {
    let runtime = CountingRuntime {
        holds: vec!["mcp_fs_read"],
    };
    let advertised = ["mcp_fs_read", "mcp_fs_write"];
    let input = availability(&runtime, &advertised, false);

    block_on(async {
        assert!(input.is_available("mcp_fs_read").await);
        assert!(!input.is_available("mcp_fs_write").await);
        assert!(!input.is_available("mcp_unadvertised").await);
    });
}

#[test]
fn a_name_a_registered_tool_owns_is_never_a_dynamic_tool() {
    let runtime = CountingRuntime {
        holds: vec!["mcp_fs_read"],
    };
    let advertised = ["mcp_fs_read"];

    block_on(async {
        assert!(
            !availability(&runtime, &advertised, true)
                .is_available("mcp_fs_read")
                .await
        );
        assert_eq!(
            availability(&runtime, &advertised, true)
                .validate("mcp_fs_read", "{}")
                .await,
            Ok(ValidationResult::NotAvailable)
        );
    });
}

#[test]
fn a_caller_with_no_runtime_finds_nothing_and_validates_nothing() {
    let advertised = ["mcp_fs_read"];
    let input = DynamicToolAvailability {
        is_registered_tool: false,
        advertised: &advertised,
        runtime: RuntimeCapabilities {
            admission: None,
            caller: None,
            catalog: None,
            access: Access::Unrestricted,
        },
    };

    block_on(async {
        assert!(!input.is_available("mcp_fs_read").await);
        assert_eq!(
            input.validate("mcp_fs_read", "{}").await,
            Ok(ValidationResult::NotAvailable)
        );
    });
}

#[test]
fn validation_goes_to_the_runtime_without_asking_what_this_step_advertised() {
    let runtime = CountingRuntime {
        holds: vec!["mcp_fs_read"],
    };
    let input = availability(&runtime, &[], false);

    block_on(async {
        assert_eq!(input.validate("mcp_fs_read", "{}").await, Ok(ValidationResult::Valid));
        assert_eq!(
            input.validate("mcp_fs_read", "[]").await,
            Ok(ValidationResult::Invalid("bad arguments: mcp_fs_read".to_owned()))
        );
        assert_eq!(
            input.validate("mcp_other", "{}").await,
            Ok(ValidationResult::NotAvailable)
        );
    });
}

#[test]
fn the_capability_record_says_which_seams_are_there_without_naming_them() {
    let runtime = CountingRuntime::default();
    let capabilities = RuntimeCapabilities {
        admission: Some(&runtime),
        caller: None,
        catalog: None,
        access: Access::Unrestricted,
    };
    let shown = format!("{capabilities:?}");

    assert!(shown.contains("admission: true"));
    assert!(shown.contains("caller: false"));
    assert!(shown.contains("catalog: false"));
}
