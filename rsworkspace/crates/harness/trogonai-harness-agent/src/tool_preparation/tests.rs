use super::*;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::repeated_reads::DuplicateReadPolicy;

use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    CallPresentation, FileMutationTool, HostToolConcurrency, HostToolEffect, HostToolExecutionPolicy,
    HostToolReplayPolicy, PermissionMode, PermissionTarget, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::target::WorkspaceTargets;
use trogonai_harness_tooling::{CommandHost, NoDynamicTools, Registry};
use trogonai_harness_types::{SessionId, ToolActivityKind, ToolCallId};
use trogonai_harness_workspace::{PathResolver, WorkspaceRoot};

use futures_executor::block_on;

/// A tool that answers only what classifying a call asks it.
struct Declared {
    spec: ToolSpec,
    entries: TargetEntries,
    commands: bool,
    parallel: bool,
    activity: ToolActivityKind,
    host_policy: Option<HostToolExecutionPolicy>,
}

impl Declared {
    fn new(name: &str, permission_target: PermissionTarget, entries: TargetEntries) -> Self {
        Self {
            spec: spec(name, permission_target),
            entries,
            commands: false,
            parallel: false,
            activity: ToolActivityKind::Read,
            host_policy: None,
        }
    }

    /// Served one call at a time by a host that declares it only reads,
    /// as a component-served read is.
    fn served_reading(mut self) -> Self {
        self.host_policy = Some(
            HostToolExecutionPolicy::new(
                HostToolEffect::ReadOnly,
                HostToolConcurrency::Serial,
                HostToolReplayPolicy::Never,
            )
            .expect("a serial read policy"),
        );
        self
    }

    const fn running_children(mut self) -> Self {
        self.activity = ToolActivityKind::Subagent;
        self
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
        self
    }

    const fn beside_others(mut self) -> Self {
        self.parallel = true;
        self
    }
}

#[async_trait(?Send)]
impl Tool for Declared {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn target_entries(&self) -> TargetEntries {
        self.entries
    }

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.commands
    }

    fn runs_in_parallel(&self) -> bool {
        self.parallel
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(self.activity)
    }

    fn host_execution_policy(&self) -> Option<HostToolExecutionPolicy> {
        self.host_policy
    }
}

/// A tool whose call is a change to a file.
struct Writing {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for Writing {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for Writing {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
        };
        Ok(MutationInput::Write {
            path: text("path")?,
            content: text("content")?,
        })
    }
}

/// A tool that declares an edit to a file under a name the harness does not ship.
struct Patching {
    spec: ToolSpec,
}

#[async_trait(?Send)]
impl Tool for Patching {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        Some(self)
    }
}

impl FileMutationTool for Patching {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ToolError::InvalidArguments(format!("{field} is required")))
        };
        Ok(MutationInput::edit(
            text("path")?,
            text("old_string")?,
            text("new_string")?,
        ))
    }
}

/// The answers a loop gives about a call.
#[derive(Default)]
struct Answers {
    idempotent: Option<CallbackTerminal>,
    validation: Option<CallbackTerminal>,
    availability: Option<CallbackTerminal>,
    stop_policy: Option<CallbackTerminal>,
    deferred: bool,
    duplicate_read_policy: DuplicateReadPolicy,
}

#[async_trait(?Send)]
impl CallClassifier for Answers {
    fn duplicate_read_policy(&self, _call: &ToolCall) -> DuplicateReadPolicy {
        self.duplicate_read_policy
    }

    async fn idempotent(&self, _call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(self.idempotent.clone())
    }

    async fn validation(&self, _call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(self.validation.clone())
    }

    async fn availability(&self, _call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(self.availability.clone())
    }

    async fn stop_policy(&self, _call: &ToolCall) -> Result<Option<CallbackTerminal>, ClassifierError> {
        Ok(self.stop_policy.clone())
    }

    async fn deferred_dynamic(&self, _call: &ToolCall) -> Result<bool, ClassifierError> {
        Ok(self.deferred)
    }
}

fn spec(name: &str, permission_target: PermissionTarget) -> ToolSpec {
    ToolSpec {
        name: tool(name),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: ToolRisk::ReadOnly,
        permission_target,
        permission_category: None,
    }
}

pub(crate) fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a static tool name")
}

pub(crate) fn registry() -> Registry {
    let mut registry = Registry::new();
    let declared = [
        Declared::new(
            "read_file",
            PermissionTarget::PathExisting,
            TargetEntries::Every(TargetEntryKind::File),
        )
        .served_reading(),
        Declared::new(
            "list_files",
            PermissionTarget::PathExisting,
            TargetEntries::Every(TargetEntryKind::Directory),
        ),
        Declared::new(
            "open_file",
            PermissionTarget::PathExisting,
            TargetEntries::Observed(ObservedEntry::Only),
        ),
        Declared::new(
            "peek_file",
            PermissionTarget::PathExisting,
            TargetEntries::Observed(ObservedEntry::Only),
        )
        .beside_others(),
        Declared::new(
            "rename_file",
            PermissionTarget::PathExisting,
            TargetEntries::Observed(ObservedEntry::Source),
        ),
        Declared::new(
            "copy_file",
            PermissionTarget::PathExisting,
            TargetEntries::Every(TargetEntryKind::File),
        ),
        Declared::new("web_search", PermissionTarget::ToolName, TargetEntries::Untracked),
        Declared::new("run_command", PermissionTarget::CommandCwd, TargetEntries::Untracked).running_commands(),
        Declared::new("subagent", PermissionTarget::ToolName, TargetEntries::Untracked).running_children(),
    ];
    for one in declared {
        registry
            .register(Arc::new(one) as Arc<dyn Tool>)
            .expect("distinct names");
    }
    registry
        .register(Arc::new(Writing {
            spec: spec("write_file", PermissionTarget::PathCreateParent),
        }) as Arc<dyn Tool>)
        .expect("distinct names");
    registry
        .register(Arc::new(Patching {
            spec: spec("patch_file", PermissionTarget::PathExisting),
        }) as Arc<dyn Tool>)
        .expect("distinct names");
    registry
}

pub(crate) fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/note.txt", "before")
        .with_file("/w/src/lib.rs", "")
        .with_directory("/w/docs")
}

fn context(files: &MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files.clone()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

pub(crate) fn call(name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        tool(name),
        arguments.to_string(),
    )
}

/// Everything a classification needs, held open for one question.
pub(crate) fn configured<T>(
    files: &MemoryFileSystem,
    advertised: &[ToolName],
    classifiers: &dyn CallClassifier,
    cancel: &CancelToken,
    run: impl FnOnce(&PreparationConfig<'_>) -> T,
) -> T {
    let registry = registry();
    let resolver = PathResolver::new(Arc::new(files.clone()));
    let targets = WorkspaceTargets::new(PathResolver::new(Arc::new(files.clone())));
    let context = context(files);
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    let command = CommandHost {
        workspace_root: &root,
        resolver: &resolver,
        target_os: TargetOs::MacOs,
        login_shell: Some(Path::new("/bin/zsh")),
    };
    let judgement = CallJudgement {
        registry: &registry,
        targets: &targets,
        context: &context,
        command: &command,
        dynamic: &NoDynamicTools,
    };
    let mutations = FileTargetPreparer::new(Arc::new(files.clone()));
    run(&PreparationConfig {
        judgement: &judgement,
        mutations: &mutations,
        advertised_dynamic: advertised,
        cancel,
        classifiers,
    })
}

fn prepared(call: &ToolCall) -> Result<Preparation, PrepareError> {
    configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(prepare_ready_call(call, config))
    })
}

pub(crate) fn candidate(call: &ToolCall) -> Candidate {
    match prepared(call).expect("the call is classified") {
        Preparation::Candidate(candidate) => candidate,
        Preparation::Terminal(terminal) => {
            panic!("this call is going to be tried, not {terminal:?}")
        }
    }
}

fn terminal(call: &ToolCall) -> Terminal {
    match prepared(call).expect("the call is classified") {
        Preparation::Terminal(terminal) => terminal,
        Preparation::Candidate(candidate) => {
            panic!("this call is over, not {candidate:?}")
        }
    }
}

fn entry(path: &str, kind: TargetEntryKind) -> ApplicableTarget {
    ApplicableTarget {
        path: path.to_owned(),
        kind,
    }
}

#[test]
fn a_call_the_provider_already_ran_is_not_one_to_classify() {
    let already = ToolCall::provider_executed(
        ToolCallId::new("c1").expect("a static call id"),
        tool("web_search"),
        "{}".to_owned(),
        "done".to_owned(),
    );

    assert_eq!(
        prepared(&already).expect_err("nothing here decides about it"),
        PrepareError::NotLifecycleReady
    );
}

#[test]
fn a_call_whose_arguments_never_parsed_is_not_one_to_classify() {
    let broken = ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        tool("read_file"),
        "{\"path\":".to_owned(),
    );

    assert_eq!(
        prepared(&broken).expect_err("nothing here decides about it"),
        PrepareError::NotLifecycleReady
    );
}

#[test]
fn a_name_nothing_answers_to_is_left_for_the_loop_to_word() {
    let over = terminal(&call("nothing_at_all", &serde_json::json!({})));

    assert_eq!(over.kind, TerminalKind::Unsupported);
    assert_eq!(over.model_output, None);
    assert_eq!(over.status, ToolStatus::Failure);
}

#[test]
fn a_name_the_model_was_told_about_is_going_to_be_tried() {
    let asked = call("mcp_notes", &serde_json::json!({ "note": "hello" }));

    let preparation = configured(
        &workspace(),
        &[tool("mcp_notes")],
        &NoClassification,
        &CancelToken::new(),
        |config| block_on(prepare_ready_call(&asked, config)),
    )
    .expect("the call is classified");

    assert_eq!(
        preparation,
        Preparation::Candidate(Candidate::of(CandidateKind::AdvertisedDynamic))
    );
}

#[test]
fn a_name_only_a_live_runtime_knows_is_going_to_be_tried() {
    let asked = call("mcp_notes", &serde_json::json!({}));
    let answers = Answers {
        deferred: true,
        ..Answers::default()
    };

    let preparation = configured(&workspace(), &[], &answers, &CancelToken::new(), |config| {
        block_on(prepare_ready_call(&asked, config))
    })
    .expect("the call is classified");

    assert_eq!(
        preparation,
        Preparation::Candidate(Candidate::of(CandidateKind::DeferredDynamic))
    );
}

#[test]
fn the_first_question_a_loop_answers_is_the_one_that_ends_the_call() {
    let asked = call("read_file", &serde_json::json!({ "path": "note.txt" }));
    let answers = Answers {
        idempotent: Some(CallbackTerminal::succeeded("already read")),
        validation: Some(CallbackTerminal::failed("no such argument")),
        ..Answers::default()
    };

    let preparation = configured(&workspace(), &[], &answers, &CancelToken::new(), |config| {
        block_on(prepare_ready_call(&asked, config))
    })
    .expect("the call is classified");

    assert_eq!(
        preparation,
        Preparation::Terminal(Terminal {
            kind: TerminalKind::IdempotentSkip,
            model_output: Some("already read".to_owned()),
            status: ToolStatus::Success,
        })
    );
}

#[test]
fn a_host_policy_can_refuse_an_idempotent_skip_for_an_uncertain_replay() {
    let asked = call("read_file", &serde_json::json!({ "path": "note.txt" }));
    let answers = Answers {
        idempotent: Some(CallbackTerminal::succeeded("already read")),
        duplicate_read_policy: DuplicateReadPolicy::DEFAULT.with_idempotent_skip(false),
        ..Answers::default()
    };

    let preparation = configured(&workspace(), &[], &answers, &CancelToken::new(), |config| {
        block_on(prepare_ready_call(&asked, config))
    })
    .expect("the call is classified");

    assert!(
        matches!(preparation, Preparation::Candidate(_)),
        "a refused idempotent skip leaves the call to run: {preparation:?}"
    );
}

#[test]
fn a_loop_that_stopped_ends_a_call_it_would_otherwise_have_tried() {
    let asked = call("read_file", &serde_json::json!({ "path": "note.txt" }));
    let answers = Answers {
        stop_policy: Some(CallbackTerminal::failed("the turn was interrupted")),
        ..Answers::default()
    };

    let preparation = configured(&workspace(), &[], &answers, &CancelToken::new(), |config| {
        block_on(prepare_ready_call(&asked, config))
    })
    .expect("the call is classified");

    assert_eq!(
        preparation,
        Preparation::Terminal(Terminal {
            kind: TerminalKind::StopPolicy,
            model_output: Some("the turn was interrupted".to_owned()),
            status: ToolStatus::Failure,
        })
    );
}

#[test]
fn a_turn_that_ended_leaves_the_call_unclassified() {
    let asked = call("read_file", &serde_json::json!({ "path": "note.txt" }));
    let cancel = CancelToken::new();
    cancel.cancel();

    let refused = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        block_on(prepare_ready_call(&asked, config))
    })
    .expect_err("the turn is over");

    assert_eq!(refused, PrepareError::Cancelled);
}

#[test]
fn a_call_that_reads_a_file_is_about_that_file() {
    let about = candidate(&call("read_file", &serde_json::json!({ "path": "note.txt" })));

    assert_eq!(about.kind, CandidateKind::Registered);
    assert_eq!(
        about.applicable_targets,
        vec![entry("/w/note.txt", TargetEntryKind::File)]
    );
}

#[test]
fn a_call_that_lists_a_directory_is_about_that_directory() {
    let about = candidate(&call("list_files", &serde_json::json!({ "path": "docs" })));

    assert_eq!(
        about.applicable_targets,
        vec![entry("/w/docs", TargetEntryKind::Directory)]
    );
}

#[test]
fn a_tool_that_cannot_say_is_told_by_what_is_there() {
    let file = candidate(&call("open_file", &serde_json::json!({ "path": "note.txt" })));
    let directory = candidate(&call("open_file", &serde_json::json!({ "path": "docs" })));

    assert_eq!(
        file.applicable_targets,
        vec![entry("/w/note.txt", TargetEntryKind::File)]
    );
    assert_eq!(
        directory.applicable_targets,
        vec![entry("/w/docs", TargetEntryKind::Directory)]
    );
}

#[test]
fn a_move_is_told_by_what_it_reads_from_and_says_so_of_both_ends() {
    let about = candidate(&call(
        "rename_file",
        &serde_json::json!({ "old_path": "note.txt", "new_path": "moved.txt" }),
    ));

    assert_eq!(about.kind, CandidateKind::Registered);
    assert_eq!(
        about.applicable_targets,
        vec![
            entry("/w/note.txt", TargetEntryKind::File),
            entry("/w/moved.txt", TargetEntryKind::File),
        ]
    );
}

/// A copy whose ends were left unproven went down the legacy path, which always
/// waits for project instructions, and the absolute paths that path needs were
/// never resolved: every attempt was deferred and none ever ran.
#[test]
fn a_copy_names_both_of_its_files() {
    let about = candidate(&call(
        "copy_file",
        &serde_json::json!({ "source": "note.txt", "destination": "copy.txt" }),
    ));

    assert_eq!(about.kind, CandidateKind::Registered);
    assert_eq!(
        about.applicable_targets,
        vec![
            entry("/w/note.txt", TargetEntryKind::File),
            entry("/w/copy.txt", TargetEntryKind::File),
        ]
    );
}

#[test]
fn a_call_whose_entry_cannot_be_looked_at_leaves_it_unproven() {
    let about = candidate(&call("open_file", &serde_json::json!({ "path": "missing.txt" })));

    assert_eq!(about.kind, CandidateKind::LegacyTargetResolution);
    assert!(about.applicable_targets.is_empty());
}

#[test]
fn a_call_that_names_nothing_worth_tracking_is_about_nothing() {
    let about = candidate(&call("web_search", &serde_json::json!({ "query": "zig" })));

    assert_eq!(about.kind, CandidateKind::Registered);
    assert!(about.applicable_targets.is_empty());
}

#[test]
fn a_call_that_spends_command_authority_is_about_where_it_would_run() {
    let about = candidate(&call(
        "run_command",
        &serde_json::json!({ "command": "ls", "cwd": "docs" }),
    ));

    assert_eq!(
        about.applicable_targets,
        vec![entry("/w/docs", TargetEntryKind::Directory)]
    );
}

#[test]
fn a_change_to_a_file_is_about_the_entry_it_would_land_on() {
    let about = candidate(&call(
        "write_file",
        &serde_json::json!({ "path": "note.txt", "content": "after" }),
    ));

    assert_eq!(about.kind, CandidateKind::Registered);
    assert_eq!(
        about.applicable_targets,
        vec![entry("/w/note.txt", TargetEntryKind::File)]
    );
}

#[test]
fn a_change_that_names_nothing_reachable_is_over_and_the_model_is_told_why() {
    let over = terminal(&call(
        "write_file",
        &serde_json::json!({ "path": "note.txt/inside.txt", "content": "after" }),
    ));

    assert_eq!(over.kind, TerminalKind::FileMutationFailure);
    assert!(
        over.model_output.is_some_and(|text| !text.is_empty()),
        "the model is told what was wrong with the way it named the file"
    );
}

#[test]
fn entries_nothing_moved_are_still_the_entries_the_call_names() {
    let asked = call("read_file", &serde_json::json!({ "path": "note.txt" }));
    let about = candidate(&asked);

    let fresh = configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(applicable_targets_fresh(&asked, &about, config))
    });

    assert!(fresh);
}

#[test]
fn an_entry_that_is_no_longer_what_it_was_is_not_the_entry_prepared_for() {
    let asked = call("open_file", &serde_json::json!({ "path": "docs" }));
    let about = Candidate {
        kind: CandidateKind::Registered,
        applicable_targets: vec![entry("/w/docs", TargetEntryKind::File)],
    };

    let fresh = configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(applicable_targets_fresh(&asked, &about, config))
    });

    assert!(!fresh, "what is at the path is a directory now");
}

#[test]
fn a_tool_that_is_gone_can_no_longer_speak_for_its_entries() {
    let asked = call("nothing_at_all", &serde_json::json!({ "path": "note.txt" }));
    let about = Candidate {
        kind: CandidateKind::Registered,
        applicable_targets: vec![entry("/w/note.txt", TargetEntryKind::File)],
    };

    let fresh = configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(applicable_targets_fresh(&asked, &about, config))
    });

    assert!(!fresh);
}

#[test]
fn a_call_nothing_local_runs_has_no_entries_to_go_stale() {
    let asked = call("mcp_notes", &serde_json::json!({}));
    let about = Candidate::of(CandidateKind::AdvertisedDynamic);

    let fresh = configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(applicable_targets_fresh(&asked, &about, config))
    });

    assert!(fresh);
}

#[test]
fn entries_that_could_not_be_proven_stay_unproven_to_be_fresh() {
    let asked = call("open_file", &serde_json::json!({ "path": "missing.txt" }));
    let about = Candidate::of(CandidateKind::LegacyTargetResolution);

    let fresh = configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        block_on(applicable_targets_fresh(&asked, &about, config))
    });

    assert!(fresh);
}

#[test]
fn a_batch_carries_every_entry_its_calls_are_about() {
    let calls = [
        call("read_file", &serde_json::json!({ "path": "note.txt" })),
        call("list_files", &serde_json::json!({ "path": "docs" })),
        call("nothing_at_all", &serde_json::json!({})),
    ];

    let batch = configured(&workspace(), &[], &NoClassification, &CancelToken::new(), |config| {
        let mut batch = PreparedCalls::of(calls.len());
        for (index, one) in calls.iter().enumerate() {
            block_on(batch.prepare(index, one, config)).expect("each call is classified");
        }
        batch
    });

    assert_eq!(batch.len(), 3);
    assert!(!batch.is_empty());
    assert_eq!(
        batch.applicable_targets(),
        [
            entry("/w/note.txt", TargetEntryKind::File),
            entry("/w/docs", TargetEntryKind::Directory),
        ]
    );
    assert!(matches!(batch.get(2), Some(Preparation::Terminal(_))));
}

#[test]
fn a_call_that_was_never_classified_is_not_one_the_batch_answers_for() {
    let batch = PreparedCalls::of(2);

    assert!(batch.get(0).is_none());
    assert!(batch.get(5).is_none());
}

#[test]
fn a_skipped_call_is_closed_as_one_that_ran_and_is_remembered() {
    let settlement = TerminalSettlement::of(TerminalKind::IdempotentSkip);
    assert_eq!(settlement.close, TerminalClose::AsRun);
    assert_eq!(settlement.memory, TerminalMemory::Recorded);
    assert!(!settlement.records_rejection);
}

#[test]
fn a_skipped_call_that_worked_and_reads_clean_is_not_an_error() {
    let settlement = TerminalSettlement::of(TerminalKind::IdempotentSkip);
    assert!(!settlement.counts_as_error(ToolStatus::Success, false));
    assert!(settlement.counts_as_error(ToolStatus::Success, true));
    assert!(settlement.counts_as_error(ToolStatus::Failure, false));
}

#[test]
fn every_other_ending_counts_against_the_step() {
    for kind in [
        TerminalKind::ValidationFailure,
        TerminalKind::AvailabilityFailure,
        TerminalKind::StopPolicy,
        TerminalKind::FileMutationFailure,
        TerminalKind::Unsupported,
    ] {
        assert!(TerminalSettlement::of(kind).counts_as_error(ToolStatus::Success, false));
    }
}

#[test]
fn only_bad_arguments_are_watched_for_coming_back() {
    assert!(TerminalSettlement::of(TerminalKind::ValidationFailure).observes_validation);
    for kind in [
        TerminalKind::IdempotentSkip,
        TerminalKind::AvailabilityFailure,
        TerminalKind::StopPolicy,
        TerminalKind::FileMutationFailure,
        TerminalKind::Unsupported,
    ] {
        assert!(!TerminalSettlement::of(kind).observes_validation);
    }
}

#[test]
fn a_call_the_loop_refused_is_labelled_rather_than_shown_as_run() {
    let settlement = TerminalSettlement::of(TerminalKind::StopPolicy);
    assert_eq!(settlement.close, TerminalClose::AsBlocked);
    assert_eq!(settlement.close.denial_label(), Some("Blocked"));
    assert_eq!(settlement.opening, RowOpening::UnlessHeldBack);
    assert!(!settlement.records_rejection);
}

#[test]
fn a_change_that_never_got_tried_is_shown_first_and_says_why() {
    let settlement = TerminalSettlement::of(TerminalKind::FileMutationFailure);
    assert_eq!(settlement.opening, RowOpening::Always);
    assert_eq!(settlement.status_detail, Some("preflight failed"));
    assert!(settlement.records_rejection);
    assert_eq!(settlement.close.denial_label(), None);
}

#[test]
fn a_name_nothing_answers_to_is_remembered_as_its_body_reads() {
    let settlement = TerminalSettlement::of(TerminalKind::Unsupported);
    assert_eq!(settlement.memory, TerminalMemory::RecordedAsTheBodyReads);
    assert!(settlement.records_rejection);
    assert_eq!(settlement.opening, RowOpening::Never);
}

#[test]
fn a_tool_that_cannot_run_here_is_recorded_against_but_not_remembered() {
    let settlement = TerminalSettlement::of(TerminalKind::AvailabilityFailure);
    assert!(settlement.records_rejection);
    assert_eq!(settlement.memory, TerminalMemory::Unrecorded);
    assert_eq!(settlement.close, TerminalClose::AsFailed);
}
