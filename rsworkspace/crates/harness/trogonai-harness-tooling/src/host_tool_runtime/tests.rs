use super::*;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_types::{SessionId, ToolCallId};
use trogonai_harness_workspace::WorkspaceRoot;

struct RecordingExecutor;

#[async_trait(?Send)]
impl HostToolExecutor for RecordingExecutor {
    async fn call(
        &self,
        call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(format!("ok for {}", call_id.as_str())))
    }
}

fn parse(manifest: &str) -> HostToolRuntime {
    let value: serde_json::Value = serde_json::from_str(manifest).expect("json");
    HostToolRuntime::parse(Some(&value), Arc::new(RecordingExecutor)).expect("manifest")
}

fn typed_definition() -> HostToolDefinition {
    HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new("lookup").expect("name"),
            description: "Look up a value".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::PathExisting,
            permission_category: None,
        },
        approval_policy: ApprovalPolicy::AskOnly,
        requires_approval: true,
        available: false,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: HostToolExecutionPolicy::default(),
        advertised: true,
        guidance: Some("Use for exact values.".to_owned()),
        presentation: CallPresentation::new(ToolActivityKind::List).labelled("Looking up", "Looked up"),
        file_mutation: None,
        arguments: crate::argument_mapping::ArgumentMapping::default(),
    }
}

#[test]
fn a_host_write_prepares_a_file_mutation_against_a_root_only_tree() {
    let mut definition = typed_definition();
    definition.spec.name = ToolName::new("write_file").expect("name");
    definition.spec.permission_target = PermissionTarget::PathCreateParent;
    definition.file_mutation = Some(HostFileMutation::Write);
    let runtime = HostToolRuntime::from_definitions(vec![definition], Arc::new(RecordingExecutor)).expect("definition");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let root = WorkspaceRoot::new("/workspace").expect("root");
    let tree = MemoryFileSystem::new().with_directory("/workspace");
    let call = trogonai_harness_types::ToolCall::local(
        ToolCallId::new("call-write").expect("id"),
        ToolName::new("write_file").expect("name"),
        r#"{"path":"src/lib.rs","content":"fn main() {}"}"#.to_owned(),
    );

    let prepared = futures_executor::block_on(crate::prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(Arc::new(tree)),
        &root,
        &call,
    ))
    .expect("a host write is a typed mutation");

    assert_eq!(prepared.target_path(), "/workspace/src/lib.rs");
}

fn prepare(
    registry: &Registry,
    call: &trogonai_harness_types::ToolCall,
) -> Result<crate::PreparedFileMutationCall, crate::MutationCallError> {
    futures_executor::block_on(crate::prepare_file_mutation_call(
        registry,
        &trogonai_harness_permissions::mutation::FileTargetPreparer::new(Arc::new(
            MemoryFileSystem::new().with_directory("/workspace"),
        )),
        &trogonai_harness_workspace::WorkspaceRoot::new("/workspace").expect("root"),
        call,
    ))
}

fn host_context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("session"),
        call_id: ToolCallId::new("c1").expect("call"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

#[test]
fn a_host_tool_reusing_a_builtin_name_runs_on_the_host_under_its_own_schema() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"note": {"type": "string"}},
        "required": ["note"],
    });
    let manifest = serde_json::json!([
        {"name": "edit_file", "description": "Annotate a ticket", "inputSchema": schema},
    ]);
    let runtime = HostToolRuntime::parse(Some(&manifest), Arc::new(RecordingExecutor))
        .expect("a reserved name is a valid host tool name");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let name = ToolName::new("edit_file").expect("name");
    let tool = registry.get(&name).expect("registered");
    let call = trogonai_harness_types::ToolCall::local(
        ToolCallId::new("c1").expect("id"),
        name,
        r#"{"note":"shipped"}"#.to_owned(),
    );

    assert!(tool.file_mutation().is_none());
    assert_eq!(tool.spec().permission_target, PermissionTarget::ToolName);
    assert_eq!(runtime.dynamic_tools()[0].input_schema, schema);
    assert_eq!(
        prepare(&registry, &call).map(|prepared| prepared.target_path().to_owned()),
        Err(crate::MutationCallError::Unsupported),
        "the builtin edit contract never sees it"
    );
    assert!(matches!(
        futures_executor::block_on(tool.call(serde_json::json!({"note": "shipped"}), &host_context())),
        Err(ToolError::Denied(_))
    ));
    let outcome = futures_executor::block_on(tool.call_admitted(
        serde_json::json!({"note": "shipped"}),
        &host_context(),
        AdmittedToolInvocation {
            turn_id: TurnId::new(1),
            input_bytes: std::num::NonZeroU64::new(18).expect("non-zero input"),
            max_result_bytes: std::num::NonZeroU64::new(1024).expect("non-zero output"),
            deadline: None,
        },
    ))
    .expect("the host executes it");
    assert_eq!(outcome.content, "ok for c1");
}

#[test]
fn a_declared_file_change_keeps_the_typed_contract_under_any_name() {
    let mut write = typed_definition();
    write.spec.name = ToolName::new("save_note").expect("name");
    write.spec.permission_target = PermissionTarget::PathCreateParent;
    write.file_mutation = Some(HostFileMutation::Write);
    let mut edit = typed_definition();
    edit.spec.name = ToolName::new("amend_note").expect("name");
    edit.spec.permission_target = PermissionTarget::PathExisting;
    edit.file_mutation = Some(HostFileMutation::Edit);
    let runtime =
        HostToolRuntime::from_definitions(vec![write, edit], Arc::new(RecordingExecutor)).expect("definitions");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let root = trogonai_harness_workspace::WorkspaceRoot::new("/workspace").expect("root");
    let call = |name: &str, arguments: &str| {
        trogonai_harness_types::ToolCall::local(
            ToolCallId::new("c1").expect("id"),
            ToolName::new(name).expect("name"),
            arguments.to_owned(),
        )
    };
    let saved = call("save_note", r#"{"path":"notes.md","content":"hi"}"#);

    let prepared = prepare(&registry, &saved).expect("a declared write is a typed mutation");

    assert_eq!(prepared.target_path(), "/workspace/notes.md");
    assert!(prepared.matches(&saved, &root));
    assert!(
        !prepared.matches(&call("write_file", r#"{"path":"notes.md","content":"hi"}"#), &root),
        "a preparation belongs to the tool that made it"
    );
    assert_eq!(
        prepare(&registry, &call("amend_note", r#"{"path":"notes.md"}"#))
            .map(|prepared| prepared.target_path().to_owned()),
        // A declared edit is admitted through the native `edit_file`
        // decode, so it is refused in that tool's words whatever it is called.
        Err(crate::MutationCallError::Arguments(
            "edit_file requires string field \"old_string\"".to_owned()
        ))
    );
}

#[test]
fn a_declared_directory_creation_names_its_directory_and_stages_nothing() {
    let mut folder = typed_definition();
    folder.spec.name = ToolName::new("make_dir").expect("name");
    folder.spec.risk = ToolRisk::Reversible;
    folder.spec.permission_target = PermissionTarget::PathCreateParent;
    folder.file_mutation = Some(HostFileMutation::CreateDirectory);
    let mut write = typed_definition();
    write.spec.name = ToolName::new("save_note").expect("name");
    write.spec.risk = ToolRisk::Irreversible;
    write.spec.permission_target = PermissionTarget::PathCreateParent;
    write.file_mutation = Some(HostFileMutation::Write);
    let runtime =
        HostToolRuntime::from_definitions(vec![folder, write], Arc::new(RecordingExecutor)).expect("definitions");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let arguments = serde_json::json!({"path": "build/out"});

    // Naming the directory is what lets auto mode treat it as the native
    // `create_folder`: an ordinary directory skips the reviewer.
    let folder = registry
        .get(&ToolName::new("make_dir").expect("name"))
        .expect("registered");
    assert_eq!(folder.created_directory(&arguments), Some("build/out".to_owned()));
    assert!(folder.file_mutation().is_none(), "nothing to stage");

    // A write names a path too, but must not pass for a directory.
    let write = registry
        .get(&ToolName::new("save_note").expect("name"))
        .expect("registered");
    assert_eq!(write.created_directory(&arguments), None);
    assert!(write.file_mutation().is_some());
}

#[test]
fn a_declared_removal_names_whatever_is_there_and_stages_nothing() {
    let mut removal = typed_definition();
    removal.spec.name = ToolName::new("discard").expect("name");
    removal.spec.risk = ToolRisk::Irreversible;
    removal.spec.permission_target = PermissionTarget::PathExisting;
    removal.file_mutation = Some(HostFileMutation::Remove);
    let runtime = HostToolRuntime::from_definitions(vec![removal], Arc::new(RecordingExecutor)).expect("definitions");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");

    let removal = registry
        .get(&ToolName::new("discard").expect("name"))
        .expect("registered");
    // A file or an empty directory, as native `delete_file` names it.
    assert_eq!(removal.target_entries(), TargetEntries::Observed(ObservedEntry::Only));
    assert!(removal.file_mutation().is_none(), "nothing to stage");
    assert_eq!(
        removal.created_directory(&serde_json::json!({"path": "old"})),
        None,
        "a removal never passes for a directory creation"
    );
}

#[test]
fn a_declared_move_or_copy_names_its_entries_as_the_native_tools_do() {
    let declared = |name: &str, mutation| {
        let mut definition = typed_definition();
        definition.spec.name = ToolName::new(name).expect("name");
        definition.spec.risk = ToolRisk::Irreversible;
        definition.spec.permission_target = PermissionTarget::ToolName;
        definition.file_mutation = Some(mutation);
        definition
    };
    let runtime = HostToolRuntime::from_definitions(
        vec![
            declared("relocate", HostFileMutation::Rename),
            declared("duplicate", HostFileMutation::Copy),
        ],
        Arc::new(RecordingExecutor),
    )
    .expect("definitions");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let tool = |name: &str| registry.get(&ToolName::new(name).expect("name")).expect("registered");

    // A move is told by what it reads from; a copy names files.
    assert_eq!(
        tool("relocate").target_entries(),
        TargetEntries::Observed(ObservedEntry::Source)
    );
    assert_eq!(
        tool("duplicate").target_entries(),
        TargetEntries::Every(TargetEntryKind::File)
    );
    for name in ["relocate", "duplicate"] {
        assert!(tool(name).file_mutation().is_none(), "{name} stages nothing");
        assert_eq!(tool(name).created_directory(&serde_json::json!({})), None);
    }
}

#[test]
fn typed_host_definitions_preserve_metadata_without_weakening_approval() {
    let runtime =
        HostToolRuntime::from_definitions(vec![typed_definition()], Arc::new(RecordingExecutor)).expect("definition");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let registered = registry
        .get(&ToolName::new("lookup").expect("name"))
        .expect("registered");

    assert_eq!(registered.spec().risk, ToolRisk::ReadOnly);
    assert_eq!(registered.target_entries(), TargetEntries::Every(TargetEntryKind::File));
    assert_eq!(registered.spec().permission_target, PermissionTarget::PathExisting);
    assert_eq!(registered.approval_policy(), ApprovalPolicy::AskOnly);
    assert!(registered.requires_approval());
    assert!(!registered.is_available(&memory_host(MemoryFileSystem::new())));
    assert!(registered.is_advertised());
    assert_eq!(registered.guidance(), Some("Use for exact values."));
    assert_eq!(
        registered.presentation(),
        CallPresentation::new(ToolActivityKind::List).labelled("Looking up", "Looked up")
    );
}

#[test]
fn typed_host_definitions_reject_behavior_the_broker_cannot_enforce() {
    for mutate in [
        |definition: &mut HostToolDefinition| definition.requires_approval = false,
        |definition: &mut HostToolDefinition| definition.provider_executed = true,
        |definition: &mut HostToolDefinition| definition.runs_in_parallel = true,
    ] {
        let mut definition = typed_definition();
        mutate(&mut definition);
        assert!(matches!(
            HostToolRuntime::from_definitions(vec![definition], Arc::new(RecordingExecutor)),
            Err(ParseError::UnsupportedHostToolBehavior)
        ));
    }
}

fn read_only_policy() -> HostToolExecutionPolicy {
    HostToolExecutionPolicy::new(
        HostToolEffect::ReadOnly,
        HostToolConcurrency::Serial,
        trogonai_harness_contracts::HostToolReplayPolicy::Never,
    )
    .expect("a serial read-only policy")
}

#[test]
fn an_admitted_tool_that_only_reads_may_need_no_approval() {
    let mut definition = typed_definition();
    definition.requires_approval = false;
    definition.execution_policy = read_only_policy();
    let runtime = HostToolRuntime::from_admitted_definitions(vec![definition.clone()], Arc::new(RecordingExecutor))
        .expect("an admitted read");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let registered = registry
        .get(&ToolName::new("lookup").expect("name"))
        .expect("registered");
    assert!(!registered.requires_approval());

    // The same descriptor from an embedder is still refused.
    assert!(matches!(
        HostToolRuntime::from_definitions(vec![definition], Arc::new(RecordingExecutor)),
        Err(ParseError::UnsupportedHostToolBehavior)
    ));
}

#[test]
fn an_admitted_tool_that_may_write_cannot_waive_approval() {
    for mutate in [
        // No declared read-only effect.
        (|_: &mut HostToolDefinition| {}) as fn(&mut HostToolDefinition),
        // Not read-only risk.
        |definition: &mut HostToolDefinition| {
            definition.spec.risk = ToolRisk::Reversible;
        },
        // Declares a file change.
        |definition: &mut HostToolDefinition| {
            definition.execution_policy = read_only_policy();
            definition.file_mutation = Some(HostFileMutation::Write);
        },
    ] {
        let mut definition = typed_definition();
        definition.requires_approval = false;
        mutate(&mut definition);
        assert!(matches!(
            HostToolRuntime::from_admitted_definitions(vec![definition], Arc::new(RecordingExecutor)),
            Err(ParseError::UnsupportedHostToolBehavior)
        ));
    }
}

#[test]
fn typed_host_definitions_require_an_object_schema() {
    let mut definition = typed_definition();
    definition.spec.input_schema = serde_json::json!(["not", "an", "object"]);

    assert!(matches!(
        HostToolRuntime::from_definitions(vec![definition], Arc::new(RecordingExecutor)),
        Err(ParseError::InvalidHostTool)
    ));
}

#[test]
fn host_tool_runtime_validates_and_preserves_raw_schemas() {
    let runtime = parse(
        r#"[{"name":"lookup","description":"Look up a value","inputSchema":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}}]"#,
    );
    assert_eq!(runtime.order().len(), 1);
    assert_eq!(runtime.dynamic_tools()[0].name.as_str(), "lookup");
    assert!(runtime.dynamic_tools()[0].input_schema.get("properties").is_some());
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let registered = registry
        .get(&ToolName::new("lookup").expect("name"))
        .expect("registered host tool");
    assert_eq!(
        registered.spec().description,
        "Look up a value",
        "the model is offered the host tool without the host's description"
    );
    assert_eq!(registered.spec().input_schema, runtime.dynamic_tools()[0].input_schema);
}

#[test]
fn host_tool_runtime_preserves_long_mcp_descriptions() {
    let description = "Tool parameter guidance. ".repeat(100);
    let manifest = format!(r#"[{{"name":"lookup","description":"{description}","inputSchema":{{}}}}]"#);
    let runtime = parse(&manifest);
    assert_eq!(runtime.dynamic_tools()[0].description, description);
}

#[test]
fn host_tool_runtime_bounds_descriptions_at_64_kib() {
    let description = "a".repeat(MAX_DESCRIPTION_BYTES + 1);
    for length in [MAX_DESCRIPTION_BYTES, MAX_DESCRIPTION_BYTES + 1] {
        let manifest = format!(
            r#"[{{"name":"lookup","description":"{}","inputSchema":{{}}}}]"#,
            &description[..length]
        );
        let value: serde_json::Value = serde_json::from_str(&manifest).expect("json");
        if length == MAX_DESCRIPTION_BYTES {
            HostToolRuntime::parse(Some(&value), Arc::new(RecordingExecutor)).expect("fits");
        } else {
            assert!(matches!(
                HostToolRuntime::parse(Some(&value), Arc::new(RecordingExecutor)),
                Err(ParseError::HostToolDescriptionTooLarge)
            ));
        }
    }
}

#[test]
fn host_tool_runtime_rejects_duplicate_and_invalid_names() {
    for manifest in [
        r#"[{"name":"bad name","description":"bad","inputSchema":{}}]"#,
        r#"[{"name":"same","description":"one","inputSchema":{}},{"name":"same","description":"two","inputSchema":{}}]"#,
    ] {
        let value: serde_json::Value = serde_json::from_str(manifest).expect("json");
        let error = HostToolRuntime::parse(Some(&value), Arc::new(RecordingExecutor)).expect_err("invalid");
        if manifest.contains("bad name") {
            assert!(matches!(error, ParseError::InvalidHostToolName));
        } else {
            assert!(matches!(error, ParseError::DuplicateHostToolName));
        }
    }
}

#[test]
fn a_host_tool_delegates_to_the_executor() {
    let runtime = parse(r#"[{"name":"lookup","description":"Look up","inputSchema":{"type":"object"}}]"#);
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let tool = registry
        .get(&ToolName::new("lookup").expect("name"))
        .expect("registered");
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("session"),
        call_id: ToolCallId::new("c1").expect("call"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let invocation = AdmittedToolInvocation {
        turn_id: TurnId::new(7),
        input_bytes: std::num::NonZeroU64::new(11).expect("non-zero input"),
        max_result_bytes: std::num::NonZeroU64::new(
            u64::try_from(OutputLimit::DEFAULT.max_bytes).expect("output limit"),
        )
        .expect("non-zero output"),
        deadline: None,
    };
    let outcome = futures_executor::block_on(tool.call_admitted(serde_json::json!({"key":"x"}), &context, invocation))
        .expect("call");
    assert_eq!(
        outcome.content, "ok for c1",
        "the executor must receive the call's own identity"
    );
}

/// Keeps the approved target each admitted call was lent.
#[derive(Default)]
struct LendingProbe {
    lent: std::sync::Mutex<Vec<Option<trogonai_harness_contracts::permission::ApprovedReadTarget>>>,
}

#[async_trait(?Send)]
impl HostToolExecutor for LendingProbe {
    async fn call(
        &self,
        _call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Denied("only admitted calls are served".to_owned()))
    }

    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        self.lent.lock().expect("probe").push(invocation.approved_read);
        Ok(ToolOutcome::text("read"))
    }
}

#[test]
fn an_approved_external_read_lends_the_handle_the_core_held() {
    let mut definition = typed_definition();
    definition.spec.name = ToolName::new("read_file").expect("name");
    definition.requires_approval = false;
    definition.execution_policy = HostToolExecutionPolicy::new(
        HostToolEffect::ReadOnly,
        HostToolConcurrency::Serial,
        definition.execution_policy.replay(),
    )
    .expect("read-only policy");
    let probe = Arc::new(LendingProbe::default());
    // As the application admits a component that only reads: unattended.
    let runtime = HostToolRuntime::from_admitted_definitions(vec![definition], probe.clone()).expect("definition");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let tool = registry
        .get(&ToolName::new("read_file").expect("name"))
        .expect("registered");
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/outside/note.txt", "approved");
    let context = ToolContext {
        host: memory_host(files),
        ..host_context()
    };
    let invocation = AdmittedToolInvocation {
        turn_id: TurnId::new(7),
        input_bytes: std::num::NonZeroU64::new(4096).expect("non-zero input"),
        max_result_bytes: std::num::NonZeroU64::new(4096).expect("non-zero output"),
        deadline: None,
    };

    futures_executor::block_on(tool.call_with_permissions(
        serde_json::json!({"path": "/outside/note.txt"}),
        &context,
        Some(invocation),
        &trogonai_harness_contracts::AllowAll,
    ))
    .expect("call");

    let lent = probe.lent.lock().expect("probe");
    let approved = lent[0].as_ref().expect("an external target is lent");
    assert_eq!(
        approved.target().canonical_path,
        std::path::PathBuf::from("/outside/note.txt")
    );
    let trogonai_harness_contracts::permission::HeldReadResource::File(file) = approved.held() else {
        panic!("a file target is lent as the file held");
    };
    // The role reads the bytes through the very handle the core judged,
    // on the host it judged them on.
    assert_eq!(
        futures_executor::block_on(file.read_range(0, 64)).expect("read"),
        b"approved"
    );
    assert_eq!(
        futures_executor::block_on(file.state()).expect("state").identity,
        approved.target().identity
    );
}

#[test]
fn more_than_sixty_four_host_tools_register_and_dispatch() {
    let manifest = serde_json::Value::Array(
        (0..80)
            .map(|index| {
                serde_json::json!({
                    "name": format!("tool_{index}"),
                    "description": "A tool",
                    "inputSchema": {"type": "object"},
                })
            })
            .collect(),
    );
    let runtime = HostToolRuntime::parse(Some(&manifest), Arc::new(RecordingExecutor)).expect("a large catalog parses");
    let definitions = (0..80)
        .map(|index| {
            let mut definition = typed_definition();
            definition.spec.name = ToolName::new(format!("typed_{index}")).expect("name");
            definition
        })
        .collect();
    HostToolRuntime::from_definitions(definitions, Arc::new(RecordingExecutor))
        .expect("typed definitions are not capped either");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("registration");
    let tool = registry
        .get(&ToolName::new("tool_79").expect("name"))
        .expect("the last tool is registered");
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("session"),
        call_id: ToolCallId::new("c1").expect("call"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    };
    let invocation = AdmittedToolInvocation {
        turn_id: TurnId::new(7),
        input_bytes: std::num::NonZeroU64::new(2).expect("non-zero input"),
        max_result_bytes: std::num::NonZeroU64::new(
            u64::try_from(OutputLimit::DEFAULT.max_bytes).expect("output limit"),
        )
        .expect("non-zero output"),
        deadline: None,
    };
    let outcome =
        futures_executor::block_on(tool.call_admitted(serde_json::json!({}), &context, invocation)).expect("call");
    assert_eq!(outcome.content, "ok for c1");
}

#[test]
fn a_result_is_bound_to_the_call_that_produced_it() {
    let expected = ToolCallId::new("c1").expect("call");
    assert_eq!(bind_result_to_call(&expected, "c1"), Ok(()));
    assert_eq!(
        bind_result_to_call(&expected, "c2"),
        Err(MismatchedToolResultError {
            expected: "c1".to_owned(),
            answered: "c2".to_owned(),
        })
    );
    assert!(
        bind_result_to_call(&expected, "").is_err(),
        "a host that echoes nothing has bound its result to nothing"
    );
}

#[test]
fn a_declared_file_change_is_script_callable_only_when_the_application_admitted_the_tool() {
    let registered = |runtime: HostToolRuntime| {
        let mut registry = Registry::new();
        runtime.register_into(&mut registry).expect("registration");
        let tool = registry
            .get(&ToolName::new("lookup").expect("name"))
            .expect("registered");
        (tool.script_callable(), tool.declared_file_change())
    };
    let executor = || Arc::new(RecordingExecutor);
    for change in [
        HostFileMutation::Write,
        HostFileMutation::Edit,
        HostFileMutation::CreateDirectory,
        HostFileMutation::Remove,
        HostFileMutation::Rename,
        HostFileMutation::Copy,
    ] {
        let mut changes = typed_definition();
        changes.file_mutation = Some(change);
        let admitted = HostToolRuntime::from_admitted_definitions(vec![changes.clone()], executor()).expect("admitted");
        assert_eq!(registered(admitted), (true, Some(change)));
        let embedders = HostToolRuntime::from_definitions(vec![changes], executor()).expect("an embedder's");
        assert_eq!(
            registered(embedders),
            (false, Some(change)),
            "nobody checked that an embedder's tool does only what it declares"
        );
    }
    let undeclared =
        HostToolRuntime::from_admitted_definitions(vec![typed_definition()], executor()).expect("admitted");
    assert_eq!(
        registered(undeclared),
        (false, None),
        "it does something nothing can report"
    );
}

#[test]
fn only_a_reader_the_application_admitted_unattended_is_script_callable() {
    let registered = |runtime: HostToolRuntime| {
        let mut registry = Registry::new();
        runtime.register_into(&mut registry).expect("registration");
        registry
            .get(&ToolName::new("lookup").expect("name"))
            .expect("registered")
            .script_callable()
    };
    let mut admitted = typed_definition();
    admitted.execution_policy = read_only_policy();
    admitted.requires_approval = false;
    let mut attended = admitted.clone();
    attended.requires_approval = true;

    let executor = || Arc::new(RecordingExecutor);
    assert!(registered(
        HostToolRuntime::from_admitted_definitions(vec![admitted], executor()).expect("an admitted read")
    ));
    assert!(
        !registered(HostToolRuntime::from_admitted_definitions(vec![attended.clone()], executor()).expect("a read")),
        "a read somebody has to approve is not one a program was given"
    );
    assert!(
        !registered(HostToolRuntime::from_definitions(vec![attended], executor()).expect("an embedder's read")),
        "an embedder's tool is not opted in by reading only"
    );
    assert!(!registered(parse(
        r#"[{"name": "lookup", "description": "Look up", "inputSchema": {"type": "object"}}]"#
    )));
}

mod hosted_policy_tests;
