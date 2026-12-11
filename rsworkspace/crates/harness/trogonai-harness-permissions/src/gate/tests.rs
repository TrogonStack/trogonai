use std::path::PathBuf;

use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{PermissionAction, PermissionTarget, ToolError, ToolRisk};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName};
use trogonai_harness_workspace::PathResolver;

use super::*;
use crate::grant::SessionGrant;
use crate::rule::{PermissionName, PermissionRule};
use crate::target::WorkspaceTargets;

fn spec(name: &str, risk: ToolRisk) -> ToolSpec {
    // A tool declares what its rules are matched against; these are the
    // declarations the cases below need, and everything else is judged by
    // its own name.
    let permission_target = match name {
        "run_command" => PermissionTarget::CommandCwd,
        "read_file" | "file_info" | "open_file" | "delete_file" => PermissionTarget::PathExisting,
        "list_files" | "glob_files" | "grep_files" | "semantic_search" => PermissionTarget::PathOptionalExisting,
        "create_folder" => PermissionTarget::PathCreateParent,
        _ => PermissionTarget::ToolName,
    };
    ToolSpec {
        name: ToolName::new(name).expect("static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target,
        risk,
        permission_category: None,
    }
}

fn context(mode: PermissionMode) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn gate(entries: &[(&str, &str, PermissionAction)]) -> RuleGate {
    RuleGate::new(PermissionRuleSet::new(
        entries
            .iter()
            .map(|(permission, pattern, action)| PermissionRule::new(*permission, *pattern, *action))
            .collect(),
    ))
}

/// `requires_approval` mirrors what a real tool's own
/// [`trogonai_harness_contracts::Tool::requires_approval`] would answer; these tests
/// exercise the rule-and-grant machinery, which is agnostic to a tool's
/// identity, so callers pass whichever posture their case needs to prove.
fn decide(
    gate: &RuleGate,
    name: &str,
    risk: ToolRisk,
    requires_approval: bool,
    arguments: serde_json::Value,
) -> PermissionDecision {
    futures_executor::block_on(gate.evaluate(
        &spec(name, risk),
        requires_approval,
        &arguments,
        &context(PermissionMode::Auto),
    ))
}

#[test]
fn a_rule_admits_the_command_it_names() {
    let gate = gate(&[("bash", "/w::git *", PermissionAction::Allow)]);
    let decision = decide(
        &gate,
        "run_command",
        ToolRisk::Irreversible,
        true,
        serde_json::json!({"command": "git status"}),
    );
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_rule_refuses_the_command_it_denies() {
    let gate = gate(&[("bash", "*", PermissionAction::Deny)]);
    let decision = decide(
        &gate,
        "run_command",
        ToolRisk::Irreversible,
        true,
        serde_json::json!({"command": "git status"}),
    );
    assert!(matches!(
        decision,
        PermissionDecision::Deny {
            denial: DenialReason::PolicyDenied,
            ..
        }
    ));
}

#[test]
fn a_session_grant_cannot_reopen_what_a_rule_closed() {
    let gate = gate(&[("bash", "*", PermissionAction::Deny)]).with_grants(grants_allowing("bash", "git status"));
    let decision = decide(
        &gate,
        "run_command",
        ToolRisk::Irreversible,
        true,
        serde_json::json!({"command": "git status"}),
    );
    assert!(!decision.is_allowed(), "{decision:?}");
}

fn grants_allowing(permission: &str, pattern: &str) -> SessionGrants {
    let mut grants = SessionGrants::new();
    grants.allow(SessionGrant::new(permission, pattern));
    grants
}

#[test]
fn a_session_grant_silences_a_rule_that_only_asks() {
    let gate = gate(&[("bash", "*", PermissionAction::Ask)]).with_grants(grants_allowing("bash", "git status"));
    let decision = decide(
        &gate,
        "run_command",
        ToolRisk::Irreversible,
        true,
        serde_json::json!({"command": "git status"}),
    );
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn an_ask_rule_without_a_grant_asks() {
    let gate = gate(&[("bash", "*", PermissionAction::Ask)]);
    let decision = decide(
        &gate,
        "run_command",
        ToolRisk::Irreversible,
        true,
        serde_json::json!({"command": "git status"}),
    );
    assert!(matches!(decision, PermissionDecision::Ask { .. }));
}

#[test]
fn silence_lets_a_read_only_call_through_and_stops_the_rest() {
    let gate = gate(&[]);
    assert!(decide(&gate, "web_search", ToolRisk::ReadOnly, false, serde_json::json!({})).is_allowed());
    let decision = decide(
        &gate,
        "run_command",
        ToolRisk::Irreversible,
        true,
        serde_json::json!({"command": "git status"}),
    );
    assert!(matches!(
        decision,
        PermissionDecision::Deny {
            denial: DenialReason::PermissionRequired,
            ..
        }
    ));
}

/// `vision` is the opposite pull in the other direction: `ToolRisk::ReadOnly` yet
/// `requires_approval: true` (trogonai_harness_contracts/src/tool.rs's `Tool::requires_approval` doc
/// comment), so a risk-keyed fallback would have wrongly let it through where this one must
/// still ask.
#[test]
fn the_fallback_is_keyed_on_requires_approval_not_risk() {
    let gate = gate(&[]);
    assert!(
        decide(
            &gate,
            "skill",
            ToolRisk::Reversible,
            false,
            serde_json::json!({"name": "reviewer"})
        )
        .is_allowed(),
        "reversible risk must not deny a tool whose own contract says it needs no approval"
    );
    assert!(
        decide(&gate, "subagent", ToolRisk::Reversible, false, serde_json::json!({})).is_allowed(),
        "reversible risk must not deny a tool whose own contract says it needs no approval"
    );
    let decision = decide(&gate, "vision", ToolRisk::ReadOnly, true, serde_json::json!({}));
    assert!(
        !decision.is_allowed(),
        "read-only risk must not admit a tool whose own contract says it needs approval: {decision:?}"
    );
}

/// A gate wired the way a real dispatch gate must be to ever reach a
/// `Plan::Path` target: `ArgumentTargets` (this file's default `gate()`)
/// refuses every such target outright (`target.rs`'s
/// `a_resolver_without_a_filesystem_refuses_a_path_rather_than_guessing`),
/// so `read_file`, `file_info`, `open_file`, `create_folder` and
/// `delete_file` could never reach the fallback under a bare gate no
/// matter what it answers. `WorkspaceTargets` is the resolver that can
/// actually walk those paths.
fn full_gate(entries: &[(&str, &str, PermissionAction)], files: MemoryFileSystem) -> RuleGate {
    gate(entries)
        .with_resolver(Arc::new(WorkspaceTargets::new(PathResolver::new(Arc::new(
            files.clone(),
        )))))
        .with_mutations(FileTargetPreparer::new(Arc::new(files)))
}

/// Every tool the production registry ships
/// (the built-in tool registry plus the
/// `terminal` and `subagent` tools the composition layer adds), judged by a `full_gate` with no rule and no grant, so
/// only each tool's own `requires_approval` answer decides it: a row is admitted exactly
/// when it declares `requires_approval: false`. `write_file` and `edit_file` are covered
/// too, even though they bypass the fallback entirely: they declare a file mutation, so
/// dispatch asks [`PermissionGate::evaluate_file_mutation`], which judges the change in
/// `decide_mutation` instead.
#[test]
fn the_shipped_registry_moves_exactly_skill_and_subagent() {
    fn files() -> MemoryFileSystem {
        MemoryFileSystem::new()
            .with_file("/w/note.txt", "hello")
            .with_directory("/w/generated")
    }

    let cases: &[(&str, ToolRisk, bool, serde_json::Value)] = &[
        ("list_files", ToolRisk::ReadOnly, false, serde_json::json!({})),
        ("glob_files", ToolRisk::ReadOnly, false, serde_json::json!({})),
        ("grep_files", ToolRisk::ReadOnly, false, serde_json::json!({})),
        (
            "read_file",
            ToolRisk::ReadOnly,
            false,
            serde_json::json!({"path": "note.txt"}),
        ),
        (
            "write_file",
            ToolRisk::Irreversible,
            true,
            serde_json::json!({"path": "note.txt", "content": "hi"}),
        ),
        (
            "edit_file",
            ToolRisk::Irreversible,
            true,
            serde_json::json!({"path": "note.txt", "content": "hi"}),
        ),
        (
            "delete_file",
            ToolRisk::Irreversible,
            true,
            serde_json::json!({"path": "note.txt"}),
        ),
        ("rename_file", ToolRisk::Irreversible, true, serde_json::json!({})),
        ("copy_file", ToolRisk::Irreversible, true, serde_json::json!({})),
        (
            "create_folder",
            ToolRisk::Reversible,
            true,
            serde_json::json!({"path": "generated/out"}),
        ),
        (
            "file_info",
            ToolRisk::ReadOnly,
            false,
            serde_json::json!({"path": "note.txt"}),
        ),
        ("memory", ToolRisk::Irreversible, true, serde_json::json!({})),
        ("semantic_search", ToolRisk::ReadOnly, false, serde_json::json!({})),
        (
            "open_file",
            ToolRisk::Reversible,
            true,
            serde_json::json!({"path": "note.txt"}),
        ),
        (
            "skill",
            ToolRisk::Reversible,
            false,
            serde_json::json!({"name": "reviewer"}),
        ),
        ("read_tool_result", ToolRisk::ReadOnly, false, serde_json::json!({})),
        ("terminal", ToolRisk::Reversible, true, serde_json::json!({})),
        ("subagent", ToolRisk::Reversible, false, serde_json::json!({})),
    ];
    assert_eq!(cases.len(), 18, "covers the whole shipped registry, not a sample of it");

    let mut admitted_despite_non_read_only_risk = Vec::new();
    for (name, risk, requires_approval, arguments) in cases {
        let gate = full_gate(&[], files());
        let spec = spec(name, *risk);
        let context = context(PermissionMode::Auto);
        let decision = futures_executor::block_on(async {
            match declaration(name) {
                Some(mutation) => {
                    gate.evaluate_file_mutation(&spec, mutation, *requires_approval, arguments, &context)
                        .await
                }
                None => gate.evaluate(&spec, *requires_approval, arguments, &context).await,
            }
        });
        // The fallback answers to `requires_approval` alone; every row's
        // expectation is exactly its own declared answer, not a
        // hand-picked subset.
        let expect_admitted = !*requires_approval;
        assert_eq!(
            decision.is_allowed(),
            expect_admitted,
            "{name}: expected admitted={expect_admitted}, got {decision:?}"
        );
        if decision.is_allowed() && *risk != ToolRisk::ReadOnly {
            admitted_despite_non_read_only_risk.push(*name);
        }
    }

    // A risk-keyed fallback would have refused every reversible or
    // irreversible tool outright; the requires_approval-keyed fallback
    // still admits precisely `skill` and `subagent`, because those two
    // are the only ones whose own contract asks for no approval despite
    // that risk. This is the row set team-lead's acceptance criterion
    // names explicitly.
    assert_eq!(
        admitted_despite_non_read_only_risk,
        vec!["skill", "subagent"],
        "skill and subagent must be the only reversible-or-worse rows this fallback admits"
    );
}

#[test]
fn yolo_asks_nothing_and_reads_no_rule() {
    let gate = gate(&[("*", "*", PermissionAction::Deny)]);
    let decision = futures_executor::block_on(gate.evaluate(
        &spec("run_command", ToolRisk::Irreversible),
        true,
        &serde_json::json!({"command": "rm -rf /"}),
        &context(PermissionMode::Yolo),
    ));
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_call_whose_target_cannot_be_derived_is_refused_not_admitted() {
    let gate = gate(&[("read", "*", PermissionAction::Allow)]);
    let decision = decide(
        &gate,
        "read_file",
        ToolRisk::ReadOnly,
        false,
        serde_json::json!({"path": "src/main.rs"}),
    );
    assert!(
        !decision.is_allowed(),
        "an allow rule must not apply to a target nobody resolved: {decision:?}"
    );
}

/// A gate that can judge writes, over a workspace containing `files`.
fn mutation_gate(entries: &[(&str, &str, PermissionAction)], files: MemoryFileSystem) -> RuleGate {
    gate(entries).with_mutations(FileTargetPreparer::new(Arc::new(files)))
}

/// A tool's declaration that its calls replace a file's contents.
struct DeclaresWrite;

impl FileMutationTool for DeclaresWrite {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Write {
            path: argument(arguments, "path")?,
            content: argument(arguments, "content")?,
        })
    }
}

/// A tool's declaration that its calls replace one span of a file.
struct DeclaresEdit;

impl FileMutationTool for DeclaresEdit {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Edit {
            path: argument(arguments, "path")?,
            old_string: argument(arguments, "old_string")?,
            new_string: argument(arguments, "new_string")?,
        })
    }
}

fn argument(arguments: &serde_json::Value, key: &str) -> Result<String, ToolError> {
    arguments
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ToolError::InvalidArguments(format!("missing `{key}`")))
}

/// What the shipped tools of these names declare.
fn declaration(name: &str) -> Option<&'static dyn FileMutationTool> {
    match name {
        "write_file" => Some(&DeclaresWrite),
        "edit_file" => Some(&DeclaresEdit),
        _ => None,
    }
}

fn mutate(
    gate: &RuleGate,
    name: &str,
    mutation: &dyn FileMutationTool,
    mode: PermissionMode,
    arguments: serde_json::Value,
) -> PermissionDecision {
    futures_executor::block_on(gate.evaluate_file_mutation(
        &spec(name, ToolRisk::Irreversible),
        mutation,
        true,
        &arguments,
        &context(mode),
    ))
}

fn write(gate: &RuleGate, mode: PermissionMode, path: &str) -> PermissionDecision {
    mutate(
        gate,
        "write_file",
        &DeclaresWrite,
        mode,
        serde_json::json!({"path": path, "content": "hello"}),
    )
}

#[test]
fn a_rule_admits_the_write_it_names() {
    let gate = mutation_gate(
        &[("edit", "src/**", PermissionAction::Allow)],
        MemoryFileSystem::new().with_file("/w/src/lib.rs", ""),
    );
    let decision = write(&gate, PermissionMode::Auto, "src/lib.rs");
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_rule_denying_a_directory_the_write_would_create_refuses_the_write() {
    let gate = mutation_gate(
        &[
            ("edit", "generated/**", PermissionAction::Allow),
            ("edit", "generated/out", PermissionAction::Deny),
        ],
        MemoryFileSystem::new().with_directory("/w/generated"),
    );
    let decision = write(&gate, PermissionMode::Auto, "generated/out/file.txt");

    assert!(
        matches!(&decision, PermissionDecision::Deny { reason, .. } if reason.contains("/w/generated/out")),
        "the denial should name the directory that earned it: {decision:?}"
    );
}

#[test]
fn a_write_no_rule_speaks_for_asks_rather_than_running() {
    let gate = mutation_gate(&[], MemoryFileSystem::new().with_file("/w/src/lib.rs", ""));
    let decision = write(&gate, PermissionMode::Auto, "src/lib.rs");
    assert!(
        matches!(&decision, PermissionDecision::Ask { reason, .. } if reason.contains("/w/src/lib.rs")),
        "{decision:?}"
    );
}

#[test]
fn a_grant_covering_the_whole_reach_silences_the_prompt() {
    let gate = mutation_gate(&[], MemoryFileSystem::new().with_file("/w/src/lib.rs", ""))
        .with_grants(grants_allowing("edit", "/w/**"));
    let decision = write(&gate, PermissionMode::Auto, "src/lib.rs");
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_grant_stored_for_the_workspace_answers_as_one_stored_for_the_session() {
    let gate = mutation_gate(&[], MemoryFileSystem::new().with_file("/w/src/lib.rs", ""))
        .with_local_grants(grants_allowing("edit", "/w/**"));
    let decision = write(&gate, PermissionMode::Auto, "src/lib.rs");
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_write_outside_the_workspace_is_judged_by_the_absolute_path_it_names() {
    let gate = mutation_gate(
        &[("edit", "/etc/**", PermissionAction::Deny)],
        MemoryFileSystem::new().with_file("/etc/hosts", ""),
    );
    let decision = write(&gate, PermissionMode::Auto, "/etc/hosts");
    assert!(
        matches!(&decision, PermissionDecision::Deny { reason, .. } if reason.contains("/etc/hosts")),
        "a path the workspace does not contain is matched as written: {decision:?}"
    );
}

#[test]
fn a_path_the_walk_cannot_reach_is_refused_even_when_nothing_would_be_asked() {
    let gate = mutation_gate(
        &[("*", "*", PermissionAction::Allow)],
        MemoryFileSystem::new().with_file("/w/src/lib.rs", ""),
    );
    let decision = write(&gate, PermissionMode::Yolo, "src/lib.rs/child.txt");
    assert!(
        !decision.is_allowed(),
        "yolo asks nothing, which is not the same as reaching anything: {decision:?}"
    );
}

#[test]
fn a_write_inside_the_workspace_runs_unasked_in_yolo() {
    let gate = mutation_gate(
        &[("*", "*", PermissionAction::Deny)],
        MemoryFileSystem::new().with_file("/w/src/lib.rs", ""),
    );
    let decision = write(&gate, PermissionMode::Yolo, "src/lib.rs");
    assert!(decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_gate_that_cannot_reach_a_filesystem_refuses_the_write_rather_than_naming_its_path() {
    let gate = gate(&[("edit", "**", PermissionAction::Allow)]);
    let decision = write(&gate, PermissionMode::Auto, "src/lib.rs");
    assert!(
        matches!(&decision, PermissionDecision::Deny { reason, .. } if reason.contains("file mutation contract")),
        "{decision:?}"
    );
}

#[test]
fn a_write_missing_what_it_would_write_is_refused() {
    let gate = mutation_gate(
        &[("edit", "**", PermissionAction::Allow)],
        MemoryFileSystem::new().with_file("/w/src/lib.rs", ""),
    );
    let decision = mutate(
        &gate,
        "write_file",
        &DeclaresWrite,
        PermissionMode::Auto,
        serde_json::json!({"path": "src/lib.rs"}),
    );
    assert!(
        matches!(&decision, PermissionDecision::Deny { reason, .. } if reason.contains("`content`")),
        "{decision:?}"
    );
}

#[test]
fn an_edit_is_judged_by_the_file_it_replaces_a_span_of() {
    let gate = mutation_gate(
        &[("edit", "src/**", PermissionAction::Allow)],
        MemoryFileSystem::new().with_file("/w/src/lib.rs", "hello"),
    );
    let decision = mutate(
        &gate,
        "edit_file",
        &DeclaresEdit,
        PermissionMode::Auto,
        serde_json::json!({"path": "src/lib.rs", "old_string": "hello", "new_string": "world"}),
    );
    assert!(decision.is_allowed(), "{decision:?}");
}

/// The declaration, not the name, is what the gate judges a change by: a host
/// tool that declares an edit under another name answers to the same `edit`
/// rules, over the same file, as `edit_file` does.
#[test]
fn a_tool_declaring_an_edit_under_another_name_is_judged_like_edit_file() {
    let files = || MemoryFileSystem::new().with_file("/w/src/lib.rs", "hello");
    let arguments = || serde_json::json!({"path": "src/lib.rs", "old_string": "hello", "new_string": "world"});

    let allowed = mutation_gate(&[("edit", "src/**", PermissionAction::Allow)], files());
    let decision = mutate(&allowed, "patch_file", &DeclaresEdit, PermissionMode::Auto, arguments());
    assert!(decision.is_allowed(), "{decision:?}");

    let denied = mutation_gate(&[("edit", "src/**", PermissionAction::Deny)], files());
    let decision = mutate(&denied, "patch_file", &DeclaresEdit, PermissionMode::Auto, arguments());
    assert!(
        matches!(&decision, PermissionDecision::Deny { reason, .. } if reason.contains("patch_file on /w/src/lib.rs")),
        "{decision:?}"
    );

    let unanswered = mutation_gate(&[], files());
    let decision = mutate(
        &unanswered,
        "patch_file",
        &DeclaresEdit,
        PermissionMode::Auto,
        arguments(),
    );
    assert!(
        matches!(&decision, PermissionDecision::Ask { reason, .. } if reason.contains("/w/src/lib.rs")),
        "{decision:?}"
    );
}

/// A tool that declares no file mutation is judged as an ordinary call, even
/// when it carries a mutation tool's name and the gate could judge changes: a
/// change nobody answered would be asked about, while an ordinary call nobody
/// answered falls back to the tool's own posture.
#[test]
fn a_tool_named_like_a_mutation_without_declaring_one_is_an_ordinary_call() {
    let gate = mutation_gate(&[], MemoryFileSystem::new().with_file("/w/src/lib.rs", ""));
    let decision = futures_executor::block_on(gate.evaluate(
        &spec("write_file", ToolRisk::Irreversible),
        true,
        &serde_json::json!({"path": "src/lib.rs", "content": "hello"}),
        &context(PermissionMode::Auto),
    ));
    assert!(
        matches!(&decision, PermissionDecision::Deny { reason, .. } if reason.contains("no rule permits it")),
        "{decision:?}"
    );
}

/// Without a preparer there is no proof to judge a declared change against, so
/// the gate refuses it as needing the contract, which is what admits it once
/// the exact change has been prepared and approved.
#[test]
fn a_declared_change_a_gate_cannot_prepare_needs_the_mutation_contract() {
    let gate = gate(&[("edit", "**", PermissionAction::Allow)]);
    let arguments = || serde_json::json!({"path": "src/lib.rs", "old_string": "a", "new_string": "b"});

    let decision = mutate(&gate, "patch_file", &DeclaresEdit, PermissionMode::Auto, arguments());
    assert!(
        matches!(
            &decision,
            PermissionDecision::Deny { reason, denial: DenialReason::PermissionRequired, rule: None }
                if reason == "patch_file is authorized through the file mutation contract, not by target"
        ),
        "{decision:?}"
    );
    let decision = futures_executor::block_on(gate.evaluate_file_mutation_execution(
        &spec("patch_file", ToolRisk::Irreversible),
        &DeclaresEdit,
        true,
        &arguments(),
        &context(PermissionMode::Auto),
    ));
    assert!(!decision.is_allowed(), "{decision:?}");

    let decision = mutate(&gate, "patch_file", &DeclaresEdit, PermissionMode::Yolo, arguments());
    assert!(decision.is_allowed(), "{decision:?}");
}

fn read_below_a_search(gate: &RuleGate, path: &str) -> Read {
    let target = trogonai_harness_contracts::permission::ResolvedReadTarget {
        canonical_path: PathBuf::from(path),
        identity: trogonai_harness_types::FileIdentity {
            device: 1,
            inode: 1,
            kind: trogonai_harness_types::FileKind::File,
            birth: trogonai_harness_types::FileBirth::default(),
        },
    };
    gate.resolved_read(
        &spec("grep_files", ToolRisk::ReadOnly),
        &target,
        &context(PermissionMode::Auto),
    )
}

#[test]
fn a_search_needs_someone_to_open_a_credential_file_below_its_root() {
    let gate = gate(&[]);

    assert_eq!(read_below_a_search(&gate, "/w/src/lib.rs"), Read::Unspecified);
    assert_eq!(read_below_a_search(&gate, "/w/.env"), Read::NeedsApproval);
    assert_eq!(
        read_below_a_search(&gate, "/home/u/.config/gh/hosts.yml"),
        Read::NeedsApproval
    );
}

#[test]
fn a_rule_a_person_wrote_opens_a_credential_file_to_a_search() {
    let gate = gate(&[("grep_files", "/w/.env", PermissionAction::Allow)]);

    assert_eq!(read_below_a_search(&gate, "/w/.env"), Read::Allow);
}

/// A host tool playing the edit role under a name of its own, which reads the file it changes.
fn declaring(name: &str, permission_category: Option<&str>) -> ToolSpec {
    ToolSpec {
        permission_target: PermissionTarget::PathExisting,
        permission_category: permission_category.map(PermissionName::new),
        ..spec(name, ToolRisk::Reversible)
    }
}

fn change(gate: &RuleGate, spec: &ToolSpec) -> PermissionDecision {
    futures_executor::block_on(gate.evaluate(
        spec,
        true,
        &serde_json::json!({"path": "src/lib.rs"}),
        &context(PermissionMode::Auto),
    ))
}

fn workspace_with_a_source_file() -> MemoryFileSystem {
    MemoryFileSystem::new().with_file("/w/src/lib.rs", "")
}

#[test]
fn an_edit_rule_admits_a_tool_that_declares_the_edit_category() {
    let gate = full_gate(
        &[("edit", "/w/**", PermissionAction::Allow)],
        workspace_with_a_source_file(),
    );
    for name in ["edit", "write"] {
        let decision = change(&gate, &declaring(name, Some("edit")));
        assert!(decision.is_allowed(), "{name}: {decision:?}");
    }
}

#[test]
fn an_edit_rule_refuses_a_tool_that_declares_the_edit_category() {
    let gate = full_gate(
        &[("edit", "/w/**", PermissionAction::Deny)],
        workspace_with_a_source_file(),
    );
    for name in ["edit", "write"] {
        let decision = change(&gate, &declaring(name, Some("edit")));
        assert!(
            matches!(
                decision,
                PermissionDecision::Deny {
                    denial: DenialReason::PolicyDenied,
                    ..
                }
            ),
            "{name}: {decision:?}"
        );
    }
}

#[test]
fn an_edit_rule_says_nothing_about_a_write_that_declares_no_category() {
    let gate = full_gate(
        &[("edit", "/w/**", PermissionAction::Deny)],
        workspace_with_a_source_file(),
    );
    let decision = change(&gate, &declaring("write", None));
    assert!(
        matches!(
            decision,
            PermissionDecision::Deny {
                denial: DenialReason::PermissionRequired,
                rule: None,
                ..
            }
        ),
        "a tool filed under its own name is not held to the edit rules: {decision:?}"
    );
}

#[test]
fn a_rule_naming_the_tool_still_holds_a_tool_that_declares_a_category() {
    let gate = full_gate(
        &[
            ("edit", "/w/**", PermissionAction::Allow),
            ("write", "/w/**", PermissionAction::Deny),
        ],
        workspace_with_a_source_file(),
    );
    let decision = change(&gate, &declaring("write", Some("edit")));
    assert!(!decision.is_allowed(), "{decision:?}");
}

#[test]
fn a_session_grant_for_the_edit_category_covers_a_tool_that_declares_it() {
    let gate = full_gate(&[], workspace_with_a_source_file()).with_grants(grants_allowing("edit", "/w/**"));
    let decision = change(&gate, &declaring("write", Some("edit")));
    assert!(decision.is_allowed(), "{decision:?}");
}
