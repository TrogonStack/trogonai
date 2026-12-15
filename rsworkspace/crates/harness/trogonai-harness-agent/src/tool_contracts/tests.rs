use super::*;
use futures_executor::block_on;
use trogonai_harness_contracts::MutationInput;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::{FileTargetPreparer, authorize_prepared};
use trogonai_harness_tooling::mutation::{FileExecutionAuthorization, MutationBinding};
use trogonai_harness_types::{ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

/// The real `write_file` component, admitted to `/workspace` over `files`.
fn write_component(files: &trogonai_harness_host::memory::MemoryFileSystem) -> trogonai_harness_tooling::Registry {
    let mut registry = trogonai_harness_tooling::Registry::new();
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &["write_file"],
            std::path::Path::new("/workspace"),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "the tool components are built"
    );
    registry
}

fn workspace_context() -> trogonai_harness_contracts::ToolContext {
    trogonai_harness_contracts::ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(trogonai_harness_host::memory::MemoryFileSystem::new()),
        session_id: trogonai_harness_types::SessionId::new("s1").unwrap(),
        call_id: trogonai_harness_types::ToolCallId::new("approved-mutation").unwrap(),
        mode: PermissionMode::Ask,
        workspace_roots: vec![std::path::PathBuf::from("/workspace")],
        home: None,
        tool_result_store: None,
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_file_change_is_admitted_by_exact_call_only_for_its_own_input_workspace_and_call() {
    let files = MemoryFileSystem::new()
        .with_directory("/workspace")
        .with_directory("/another-workspace");
    let registry = write_component(&files);
    let input = MutationInput::Write {
        path: "effect.txt".into(),
        content: "exact approved bytes".into(),
    };
    let proof_in = |root: &str| {
        block_on(FileTargetPreparer::new(Arc::new(files.clone())).prepare(&WorkspaceRoot::new(root).unwrap(), &input))
            .unwrap()
    };
    let call = |arguments: serde_json::Value| {
        ToolCall::local(
            ToolCallId::new("approved-mutation").unwrap(),
            ToolName::new("write_file").unwrap(),
            arguments.to_string(),
        )
    };
    let approved = call(serde_json::json!({"path":"effect.txt","content":"exact approved bytes"}));
    let grants = SessionGrants::new();
    fn request<'a>(
        call: &ToolCall,
        authorization: FileExecutionAuthorization<'a>,
        grants: &'a SessionGrants,
    ) -> ToolExecutionRequest<'a> {
        ToolExecutionRequest::new(
            call.clone(),
            ToolExecutionAuthority::FileMutation(Box::new(authorization)),
            grants,
            &[],
            8192,
        )
    }
    /// Asks the request's authority the question the ACP and `ask`
    /// frontends ask, for the request's own call in `context`'s workspace.
    trait AdmitsExactCall {
        fn admits_exact_call(
            &self,
            registry: &trogonai_harness_tooling::Registry,
            context: &trogonai_harness_contracts::ToolContext,
        ) -> bool;
    }
    impl AdmitsExactCall for ToolExecutionRequest<'_> {
        fn admits_exact_call(
            &self,
            registry: &trogonai_harness_tooling::Registry,
            context: &trogonai_harness_contracts::ToolContext,
        ) -> bool {
            self.authority
                .admits_exact_call(registry, context.primary_root(), &self.call)
        }
    }
    let context = workspace_context();

    assert!(
        request(
            &approved,
            FileExecutionAuthorization::new(input.clone(), authorize_prepared(proof_in("/workspace"))),
            &grants,
        )
        .admits_exact_call(&registry, &context),
        "the call the change was approved for is admitted"
    );
    let changed = call(serde_json::json!({"path":"other.txt","content":"unapproved"}));
    assert!(
        !request(
            &changed,
            FileExecutionAuthorization::new(input.clone(), authorize_prepared(proof_in("/workspace"))),
            &grants,
        )
        .admits_exact_call(&registry, &context),
        "other arguments are not the approved change"
    );
    assert!(
        !request(
            &approved,
            FileExecutionAuthorization::new(input.clone(), authorize_prepared(proof_in("/another-workspace"))),
            &grants,
        )
        .admits_exact_call(&registry, &context),
        "a change approved in another workspace is not this one"
    );
    let change = trogonai_harness_tooling::mutation_change::MutationChange::derive(
        &input,
        trogonai_harness_contracts::Preimage::Absent,
    )
    .unwrap();
    let bound_elsewhere = trogonai_harness_tooling::mutation_prepare::prepared_mutation(
        &change,
        MutationBinding::new("different-call", &approved.arguments_json),
        &input,
        authorize_prepared(proof_in("/workspace")),
    )
    .unwrap();
    assert!(
        !request(
            &approved,
            FileExecutionAuthorization::from_prepared(input.clone(), bound_elsewhere),
            &grants,
        )
        .admits_exact_call(&registry, &context),
        "a change prepared for another call is not this call's"
    );
}

#[test]
fn a_publication_is_degraded_only_when_a_surface_that_had_something_failed() {
    let skipped = SecondaryPublicationReport {
        diff: SecondarySinkOutcome::Skipped,
        tracker: SecondarySinkOutcome::Published,
    };
    assert!(!skipped.degraded());
    assert!(
        SecondaryPublicationReport {
            diff: SecondarySinkOutcome::Failed,
            tracker: SecondarySinkOutcome::Published,
        }
        .degraded()
    );
}

#[test]
fn a_host_without_tools_fails_the_call_rather_than_answering_it() {
    let result = ToolExecutionResult::unavailable_host();
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(!result.cancelled);
}

#[test]
fn a_cancelled_call_is_a_failure_that_says_it_was_cancelled() {
    let result = ToolExecutionResult::cancelled();
    assert!(result.cancelled);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result.model_output,
        "command cancelled
"
    );
}

#[test]
fn a_call_that_failed_while_nothing_asked_it_to_stop_simply_failed() {
    let fault = ExecutionFault::of(&ToolRunError::Cancelled, false);
    assert_eq!(fault, ExecutionFault::Failed);
    assert!(!fault.is_cancellation());
}

#[test]
fn a_call_stopped_while_the_turn_is_stopping_is_a_cancellation() {
    let fault = ExecutionFault::of(&ToolRunError::Cancelled, true);
    assert_eq!(fault, ExecutionFault::Cancelled);
    assert!(fault.is_cancellation());
    assert!(fault.retry_started());
}

#[test]
fn a_retry_stopped_before_it_started_did_not_happen() {
    let fault = ExecutionFault::of(&ToolRunError::CancelledBeforeExecution, true);
    assert_eq!(fault, ExecutionFault::CancelledBeforeStarting);
    assert!(fault.is_cancellation());
    assert!(!fault.retry_started());
}

#[test]
fn an_ordinary_failure_is_never_read_as_a_cancellation() {
    let fault = ExecutionFault::of(&ToolRunError::Failed("boom".to_owned()), true);
    assert_eq!(fault, ExecutionFault::Failed);
    assert!(!fault.is_cancellation());
    assert!(fault.retry_started());
}

#[test]
fn an_authority_carries_the_mode_it_was_built_with() {
    let authority = LiveToolAuthority::new(1, "root", PermissionMode::Ask);
    assert_eq!(authority.permission_mode, PermissionMode::Ask);
    assert!(authority.tools.is_empty());
}

fn upfront_tool(name: &str) -> SelectedDynamicTool {
    SelectedDynamicTool {
        name: name.to_owned(),
        schema_json: "{}".to_owned(),
        mcp_binding: None,
    }
}

#[test]
fn upfront_tools_are_complete_when_the_host_offers_every_tool_the_catalog_chose() {
    let upfront = UpfrontMcpTools::offered(vec![upfront_tool("a"), upfront_tool("b")], 2, true);

    assert!(upfront.complete_with(2));
}

#[test]
fn a_tool_the_host_dropped_leaves_upfront_tools_incomplete() {
    let upfront = UpfrontMcpTools::offered(vec![upfront_tool("a")], 2, true);

    assert!(!upfront.complete_with(1));
}

#[test]
fn a_catalog_that_left_tools_behind_search_is_never_complete() {
    let upfront = UpfrontMcpTools::offered(vec![upfront_tool("a")], 1, false);

    assert!(!upfront.complete_with(1));
}

#[test]
fn a_tool_the_turn_could_not_record_leaves_upfront_tools_incomplete() {
    let upfront = UpfrontMcpTools::offered(vec![upfront_tool("a"), upfront_tool("b")], 2, true);

    assert!(!upfront.complete_with(1));
}
