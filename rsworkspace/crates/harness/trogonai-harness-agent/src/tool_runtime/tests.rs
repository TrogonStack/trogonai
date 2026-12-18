use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    AllowAll, ApprovalPolicy, CallPresentation, FileMutationTool, HostToolExecutionPolicy, ModelContentKind,
    PermissionMode, PermissionTarget, Tool, ToolError, ToolObservations, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::Host;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, memory_host};
use trogonai_harness_mcp::call_result::CallResult;
use trogonai_harness_mcp::runtime::RuntimeError;
use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_tooling::argument_mapping::ArgumentMapping;
use trogonai_harness_tooling::host_tool_runtime::HostToolDefinition;
use trogonai_harness_tooling::mcp_features::INPUT_REQUIRED_FAILURE;
use trogonai_harness_tooling::mcp_registry::unsupported_tool_message;
use trogonai_harness_tooling::{HostFileMutation, HostToolExecutor, HostToolRuntime, TracedPayloads};
use trogonai_harness_types::{SessionId, ToolActivityKind, ToolCallId, ToolName, ToolResultMemory, ToolUsage, TurnId};

use super::*;
use crate::tool_contracts::LiveToolAuthority;
use trogonai_harness_contracts::RetainedMutation;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_permissions::FileTargetPreparer;
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;

static NOTHING_GRANTED: SessionGrants = SessionGrants::new();

/// What a probe answers a call with.
#[derive(Clone)]
enum Reply {
    Answers(ToolOutcome),
    Fails(String),
    Reports(String, Box<ToolObservations>),
    Cancels,
}

/// A tool that answers however the test told it to.
struct Probe {
    spec: ToolSpec,
    available: bool,
    rejects: Option<String>,
    reply: Reply,
    declares_mutation: bool,
}

impl Probe {
    fn new(name: &str) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            available: true,
            rejects: None,
            reply: Reply::Answers(ToolOutcome::text("ran")),
            declares_mutation: false,
        }
    }

    fn answering(mut self, outcome: ToolOutcome) -> Self {
        self.reply = Reply::Answers(outcome);
        self
    }

    fn failing(mut self, body: &str) -> Self {
        self.reply = Reply::Fails(body.to_owned());
        self
    }

    fn cancelling(mut self) -> Self {
        self.reply = Reply::Cancels;
        self
    }

    fn reporting(mut self, message: &str, observations: ToolObservations) -> Self {
        self.reply = Reply::Reports(message.to_owned(), Box::new(observations));
        self
    }

    fn unavailable(mut self) -> Self {
        self.available = false;
        self
    }

    fn rejecting(mut self, reason: &str) -> Self {
        self.rejects = Some(reason.to_owned());
        self
    }

    fn declaring_file_mutation(mut self) -> Self {
        self.declares_mutation = true;
        self
    }
}

#[async_trait(?Send)]
impl Tool for Probe {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        match &self.reply {
            Reply::Answers(outcome) => Ok(outcome.clone()),
            Reply::Fails(body) => Err(ToolError::Failed(body.clone())),
            Reply::Reports(message, observations) => Err(ToolError::Reported {
                message: message.clone(),
                observations: observations.clone(),
            }),
            Reply::Cancels => Err(ToolError::Cancelled),
        }
    }

    fn is_available(&self, _host: &Host) -> bool {
        self.available
    }

    fn unavailable_reason(&self, _host: &Host) -> String {
        "no local runtime is installed".to_owned()
    }

    fn validate(&self, _arguments: &serde_json::Value) -> Result<(), String> {
        match &self.rejects {
            Some(reason) => Err(reason.clone()),
            None => Ok(()),
        }
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.declares_mutation.then_some(self as &dyn FileMutationTool)
    }

    fn host_execution_policy(&self) -> Option<HostToolExecutionPolicy> {
        self.declares_mutation.then(HostToolExecutionPolicy::default)
    }
}

impl FileMutationTool for Probe {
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

struct HostEditExecutor;

#[async_trait(?Send)]
impl HostToolExecutor for HostEditExecutor {
    async fn call(
        &self,
        _call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("host result"))
    }
}

fn host_edit_registry() -> Registry {
    let definition = HostToolDefinition {
        spec: ToolSpec {
            name: ToolName::new("edit").expect("a host tool may be named edit"),
            description: "Edit a note through the host".to_owned(),
            input_schema: serde_json::json!({"type": "object"}),
            risk: ToolRisk::Irreversible,
            permission_target: PermissionTarget::PathExisting,
            permission_category: None,
        },
        approval_policy: ApprovalPolicy::AskOnly,
        requires_approval: true,
        available: true,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: HostToolExecutionPolicy::default(),
        advertised: true,
        guidance: None,
        presentation: CallPresentation::new(ToolActivityKind::Edit),
        file_mutation: Some(HostFileMutation::Edit),
        arguments: ArgumentMapping::default(),
    };
    let runtime = HostToolRuntime::from_definitions(vec![definition], Arc::new(HostEditExecutor))
        .expect("the host edit declaration is valid");
    let mut registry = Registry::new();
    runtime.register_into(&mut registry).expect("one host tool");
    registry
}

/// An MCP runtime that answers every call the same way.
struct Answering(Result<Option<CallResult>, RuntimeError>);

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for Answering {
    async fn call(&self, _name: &str, _arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        self.0.clone()
    }
}

/// An MCP admission that answers every `has`/`validate` question the
/// same way, regardless of the name or arguments asked about -- a test
/// that wants a name-dependent answer builds its own catalogue at the
/// `trogonai-harness-mcp`/`ask` layer instead; this one only stands in for whichever
/// single answer `validate_tool_call` needs a `machine.admission` to
/// give.
struct Admitting(Result<ValidationResult, RuntimeError>);

#[async_trait::async_trait(?Send)]
impl DynamicToolAdmission for Admitting {
    async fn has(&self, _name: &str, _access: Access<'_>) -> bool {
        matches!(self.0, Ok(ValidationResult::Valid))
    }

    async fn validate(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        self.0.clone()
    }
}

/// A catalogue of one server with two tools, read as a code-mode program
/// would read it.
struct Listing;

impl Listing {
    fn tools() -> Vec<trogonai_harness_mcp::runtime::DirectoryTool> {
        ["list", "get"]
            .into_iter()
            .map(|name| trogonai_harness_mcp::runtime::DirectoryTool {
                name: format!("mcp__docs__{name}"),
                server: "docs".to_owned(),
                description: format!("{name} documents"),
                input_schema_json: Some(r#"{"type":"object","required":["id"]}"#.to_owned()),
            })
            .collect()
    }
}

#[async_trait::async_trait(?Send)]
impl DynamicToolDirectory for Listing {
    async fn servers(
        &self,
        _access: Access<'_>,
    ) -> Result<Vec<trogonai_harness_mcp::runtime::DirectoryServer>, RuntimeError> {
        Ok(vec![trogonai_harness_mcp::runtime::DirectoryServer {
            server: "docs".to_owned(),
            description: Some("Team documents".to_owned()),
            tools: 2,
        }])
    }

    async fn search(
        &self,
        search: trogonai_harness_mcp::runtime::DirectorySearch<'_>,
        _access: Access<'_>,
    ) -> Result<Vec<trogonai_harness_mcp::runtime::DirectoryTool>, RuntimeError> {
        Ok(Self::tools()
            .into_iter()
            .filter(|tool| tool.name.contains(search.text))
            .map(|mut tool| {
                if search.detail != trogonai_harness_host::SearchDetail::Schema {
                    tool.input_schema_json = None;
                }
                tool
            })
            .collect())
    }

    async fn describe(
        &self,
        name: &str,
        _access: Access<'_>,
    ) -> Result<Option<trogonai_harness_mcp::runtime::DirectoryTool>, RuntimeError> {
        Ok(Self::tools().into_iter().find(|tool| tool.name == name))
    }
}

/// A journal that keeps what it was told.
#[derive(Default)]
struct Recording(Mutex<Vec<TracedToolCall>>);

impl ToolCallJournal for Recording {
    fn record(&self, call: TracedToolCall) {
        self.0
            .lock()
            .expect("the journal outlives every call it records")
            .push(call);
    }
}

/// Everything a test runs a call against.
struct Fixtures {
    dispatcher: Dispatcher,
    context: ToolContext,
    clock: FixedClock,
    journal: Recording,
    dynamic_tools: Option<Arc<dyn DynamicToolCaller>>,
    admission: Option<Admitting>,
    directory: Option<Listing>,
}

impl Fixtures {
    fn with(tool: Probe) -> Self {
        Self::with_registry(Registry::new().with(Arc::new(tool)).expect("a registry of one"))
    }

    fn with_registry(registry: Registry) -> Self {
        Self {
            dispatcher: Dispatcher::new(registry, Arc::new(AllowAll)),
            context: ToolContext {
                cancel: trogonai_harness_host::cancel::CancelToken::new(),
                trace_parent: None,
                host: memory_host(MemoryFileSystem::new()),
                session_id: SessionId::new("s1").expect("a static session id"),
                call_id: ToolCallId::new("c1").expect("a static call id"),
                mode: PermissionMode::Yolo,
                workspace_roots: vec![PathBuf::from("/w")],
                home: None,
                tool_result_store: None,
            },
            clock: FixedClock::new(),
            journal: Recording::default(),
            dynamic_tools: None,
            admission: None,
            directory: None,
        }
    }

    fn new() -> Self {
        Self::with(Probe::new("probe"))
    }

    fn reaching(mut self, answer: Result<Option<CallResult>, RuntimeError>) -> Self {
        self.dynamic_tools = Some(Arc::new(Answering(answer)));
        self
    }

    fn admitting(mut self, answer: Result<ValidationResult, RuntimeError>) -> Self {
        self.admission = Some(Admitting(answer));
        self
    }

    fn listing(mut self) -> Self {
        self.directory = Some(Listing);
        self
    }

    fn machine(&self) -> ToolMachine<'_> {
        ToolMachine {
            dispatcher: &self.dispatcher,
            context: &self.context,
            clock: &self.clock,
            dynamic_tools: self.dynamic_tools.as_ref(),
            admission: self
                .admission
                .as_ref()
                .map(|admission| admission as &dyn DynamicToolAdmission),
            directory: self
                .directory
                .as_ref()
                .map(|directory| directory as &dyn DynamicToolDirectory),
            approver: None,
            mutations: None,
            journal: Some(&self.journal),
            script_replay: None,
            turn_source: trogonai_harness_types::TurnSource::Process,
            subagent: None,
        }
    }

    fn journalled(&self) -> Vec<TracedToolCall> {
        self.journal
            .0
            .lock()
            .expect("the journal outlives every call it records")
            .clone()
    }
}

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments_json.to_owned(),
    )
}

fn run(fixtures: &Fixtures, name: &str, advertised: &[String]) -> ToolExecutionResult {
    block_on(execute_tool_call(
        &fixtures.machine(),
        advertised,
        &NOTHING_GRANTED,
        call(name, "{}"),
        8_000,
    ))
    .expect("a call on the ordinary authority always produces a result")
}

fn advertised(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

#[test]
fn a_call_naming_a_registered_tool_runs_it() {
    let fixtures = Fixtures::new();
    let result = run(&fixtures, "probe", &[]);
    assert_eq!(result.model_output, "ran");
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(!result.finish_turn);
    assert!(!result.cancelled);
}

#[test]
fn what_a_call_reported_on_its_way_out_is_read_off_the_result() {
    let usage = ToolUsage {
        input_tokens: 3,
        output_tokens: 5,
        web_search_requests: 1,
    };
    let fixtures = Fixtures::with(
        Probe::new("probe").answering(
            ToolOutcome::text("ran")
                .reporting_usage(usage)
                .selecting_tool(trogonai_harness_contracts::SelectedDynamicTool {
                    name: ToolName::new("mcp_fs_read").expect("a static tool name"),
                    schema_json: r#"{"type":"object"}"#.to_owned(),
                    binding: None,
                })
                .noticing("say this too"),
        ),
    );

    let result = run(&fixtures, "probe", &[]);

    assert_eq!(result.inner_usage, Some(usage));
    assert_eq!(
        result.selected_dynamic_tool,
        Some(SelectedDynamicTool {
            name: "mcp_fs_read".to_owned(),
            schema_json: r#"{"type":"object"}"#.to_owned(),
            mcp_binding: None,
        }),
    );
    assert_eq!(result.context_notices, vec!["say this too".to_owned()]);
    assert!(
        !result.finish_turn,
        "a call that reported something is still an ordinary step"
    );
}

#[test]
fn a_complete_skill_reaches_the_transcript_builder_as_one() {
    let fixtures = Fixtures::with(Probe::new("probe").answering(ToolOutcome::text("the skill").as_complete_skill()));

    let result = run(&fixtures, "probe", &[]);

    assert_eq!(result.model_content_kind, ModelContentKind::CompleteSkill);
}

#[test]
fn a_call_an_mcp_server_is_waiting_on_ends_the_turn() {
    let fixtures = Fixtures::with(Probe::new("probe").reporting(
        "the server wants two arguments",
        ToolObservations {
            turn_ending: Some(TurnEnding::McpInputRequired),
            ..ToolObservations::default()
        },
    ));

    let result = run(&fixtures, "probe", &[]);

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(result.finish_turn);
    assert_eq!(
        result.status_detail.as_deref(),
        Some(TurnEnding::McpInputRequired.detail()),
    );
}

#[test]
fn a_failure_body_a_waiting_server_produces_ends_the_turn_too() {
    let fixtures = Fixtures::with(Probe::new("probe").failing(INPUT_REQUIRED_FAILURE));

    let result = run(&fixtures, "probe", &[]);

    assert!(
        result.finish_turn,
        "the body is the whole report when nothing observed the ending"
    );
    assert_eq!(
        result.status_detail.as_deref(),
        Some(TurnEnding::McpInputRequired.detail()),
    );
}

#[test]
fn an_ordinary_failure_does_not_end_the_turn() {
    let fixtures = Fixtures::with(Probe::new("probe").failing("the path does not exist"));

    let result = run(&fixtures, "probe", &[]);

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(!result.finish_turn);
    assert_eq!(result.status_detail, None);
}

#[test]
fn a_name_nothing_is_registered_under_is_told_it_is_unsupported() {
    let fixtures = Fixtures::new();
    assert_eq!(
        run(&fixtures, "nothing_at_all", &[]).model_output,
        unsupported_tool_message("nothing_at_all"),
    );
}

#[test]
fn a_dynamic_tool_the_model_never_selected_is_told_to_select_it_first() {
    let fixtures = Fixtures::new().reaching(Ok(Some(CallResult::default())));
    assert_eq!(
        run(&fixtures, "mcp_fs_read", &[]).model_output,
        trogonai_harness_mcp::runtime::not_selected_output("mcp_fs_read"),
    );
}

#[test]
fn a_dynamic_tool_the_model_selected_runs_on_the_same_gate_as_any_other() {
    let fixtures = Fixtures::new().reaching(Ok(Some(CallResult {
        model_output: "mcp ok".to_owned(),
        ..CallResult::default()
    })));

    let result = run(&fixtures, "mcp_fs_read", &advertised("mcp_fs_read"));

    assert_eq!(result.model_output, "mcp ok");
    assert_eq!(result.status, ToolExecutionStatus::Success);
}

#[test]
fn a_tool_this_host_cannot_run_is_refused_before_it_runs() {
    let fixtures = Fixtures::with(Probe::new("probe").unavailable());

    assert_eq!(
        tool_availability(&fixtures.machine(), &call("probe", "{}")).as_deref(),
        Some("no local runtime is installed"),
    );
    assert_eq!(
        tool_availability(&fixtures.machine(), &call("nothing_at_all", "{}")),
        None,
        "a name nothing is registered under is answered by the prelude, not here"
    );

    let result = run(&fixtures, "probe", &[]);
    assert_eq!(result.model_output, "no local runtime is installed");
    assert_eq!(
        result.tool_result_memory, None,
        "nothing ran, so there is no result for the session to remember"
    );
}

#[test]
fn a_call_already_classified_is_refused_where_it_runs_instead() {
    let fixtures = Fixtures::with(Probe::new("probe").unavailable());
    let mut request = ToolExecutionRequest::new(
        call("probe", "{}"),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.classification_complete = true;

    let result = block_on(execute_authorized(&fixtures.machine(), request)).expect("a refusal is still a result");

    assert_eq!(result.model_output, "no local runtime is installed");
    assert!(
        result.tool_result_memory.is_some(),
        "the same refusal, reached through dispatch rather than ahead of it"
    );
}

#[test]
fn a_child_calling_a_tool_its_authority_does_not_cover_gets_no_result() {
    let fixtures = Fixtures::new();
    let mut request = ToolExecutionRequest::new(
        call("probe", "{}"),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.live_authority = Some(LiveToolAuthority::new(1, "root", PermissionMode::Yolo));

    let error = block_on(execute_authorized(&fixtures.machine(), request))
        .expect_err("an authority that does not cover the call produces nothing");

    assert!(matches!(&error, ToolRunError::Failed(name) if name == LIVE_AUTHORITY_UNAVAILABLE));
    assert!(
        fixtures.journalled().is_empty(),
        "nothing ran, so there is nothing to write down"
    );
}

#[test]
fn a_child_calling_a_tool_its_authority_covers_runs_it() {
    let fixtures = Fixtures::new();
    let mut authority = LiveToolAuthority::new(1, "root", PermissionMode::Yolo);
    authority.tools = vec!["probe".to_owned()];
    let mut request = ToolExecutionRequest::new(
        call("probe", "{}"),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.live_authority = Some(authority);

    let result = block_on(execute_authorized(&fixtures.machine(), request)).expect("a result");

    assert_eq!(result.model_output, "ran");
}

#[test]
fn a_child_reaches_only_the_dynamic_tools_its_authority_names() {
    let fixtures = Fixtures::new().reaching(Ok(Some(CallResult {
        model_output: "mcp ok".to_owned(),
        ..CallResult::default()
    })));
    let mut authority = LiveToolAuthority::new(1, "root", PermissionMode::Yolo);
    authority.integrations = vec!["mcp_fs_read".to_owned()];
    let mut request = ToolExecutionRequest::new(
        call("mcp_fs_read", "{}"),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.live_authority = Some(authority);

    let result = block_on(execute_authorized(&fixtures.machine(), request)).expect("a result");

    assert_eq!(
        result.model_output, "mcp ok",
        "the integrations the authority names are what it advertised"
    );
}

#[test]
fn what_a_finished_call_did_is_written_down() {
    let fixtures = Fixtures::new();
    fixtures.clock.advance(Duration::from_millis(1_700_000_000_000));

    run(&fixtures, "probe", &[]);

    let written = fixtures.journalled();
    assert_eq!(written.len(), 1);
    let record = &written[0];
    assert_eq!(record.name().text(), "probe");
    assert!(record.succeeded());
    assert_eq!(
        record.started_at(),
        std::time::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000),
        "the time is the machine's clock, not the wall's"
    );
    let TracedPayloads::Recorded { arguments, result } = record.payloads() else {
        panic!("a probe withholds nothing");
    };
    assert_eq!(arguments.text(), "{}");
    assert_eq!(result.text(), "ran");
}

#[test]
fn a_call_that_failed_is_written_down_as_having_failed() {
    let fixtures = Fixtures::with(Probe::new("probe").failing("the path does not exist"));

    run(&fixtures, "probe", &[]);

    let written = fixtures.journalled();
    assert_eq!(written.len(), 1);
    assert!(!written[0].succeeded());
}

#[test]
/// A cancelled call is journaled the same as any other outcome.
fn a_cancelled_call_is_still_journaled() {
    let fixtures = Fixtures::with(Probe::new("probe").cancelling());

    let result = run(&fixtures, "probe", &[]);

    assert!(result.cancelled);
    let written = fixtures.journalled();
    assert_eq!(written.len(), 1);
}

#[test]
fn a_host_that_keeps_no_journal_still_runs_the_call() {
    let fixtures = Fixtures::new();
    let mut machine = fixtures.machine();
    machine.journal = None;

    let result = block_on(execute_tool_call(
        &machine,
        &[],
        &NOTHING_GRANTED,
        call("probe", "{}"),
        8_000,
    ))
    .expect("a result");

    assert_eq!(result.model_output, "ran");
    assert!(fixtures.journalled().is_empty());
}

#[test]
fn validation_answers_for_a_registered_tool_and_for_one_that_is_not() {
    let fixtures = Fixtures::new().admitting(Ok(ValidationResult::Valid));
    let machine = fixtures.machine();

    assert!(matches!(
        block_on(validate_tool_call(&machine, &[], &call("probe", "{}"))),
        Ok(ToolCallValidation::Valid),
    ));
    // Admission answers `mcp_fs_read` the same way whether or not this
    // step advertised it: existence in the catalogue is what admits a
    // dynamic tool, not the per-step advertised list. See
    // `validate_tool_call`'s own doc comment.
    assert!(matches!(
        block_on(validate_tool_call(&machine, &[], &call("mcp_fs_read", "{}"))),
        Ok(ToolCallValidation::Valid),
    ));
}

#[test]
fn a_dynamic_name_the_catalogue_does_not_have_is_not_registered() {
    let fixtures = Fixtures::new().admitting(Ok(ValidationResult::NotAvailable));
    let machine = fixtures.machine();

    assert!(matches!(
        block_on(validate_tool_call(&machine, &[], &call("nothing_at_all", "{}"))),
        Ok(ToolCallValidation::NotRegistered),
    ));
}

#[test]
fn a_dynamic_name_is_not_registered_when_nothing_is_wired_to_admit_it() {
    let fixtures = Fixtures::new();
    let machine = fixtures.machine();

    assert!(matches!(
        block_on(validate_tool_call(&machine, &[], &call("nothing_at_all", "{}"))),
        Ok(ToolCallValidation::NotRegistered),
    ));
}

#[test]
fn admission_reports_the_reason_a_dynamic_tool_call_is_invalid() {
    let fixtures = Fixtures::new().admitting(Ok(ValidationResult::Invalid("bad arguments".to_owned())));
    let machine = fixtures.machine();

    let Ok(ToolCallValidation::Failure(reason)) =
        block_on(validate_tool_call(&machine, &[], &call("mcp_fs_read", "{}")))
    else {
        panic!("expected a failure");
    };
    assert_eq!(reason, "bad arguments");
}

#[test]
fn a_call_fails_when_admission_itself_could_not_be_asked() {
    let fixtures = Fixtures::new().admitting(Err(RuntimeError::failed("no route to the server")));
    let machine = fixtures.machine();

    let error = block_on(validate_tool_call(&machine, &[], &call("mcp_fs_read", "{}")))
        .expect_err("admission's own failure to answer propagates");
    assert!(error.reason.contains("no route to the server"), "{}", error.reason);
}

#[test]
fn arguments_that_are_not_json_are_a_failure_the_model_is_told_about() {
    let fixtures = Fixtures::new();
    let Ok(ToolCallValidation::Failure(reason)) = block_on(validate_tool_call(
        &fixtures.machine(),
        &[],
        &call("probe", "{not json"),
    )) else {
        panic!("expected a failure");
    };
    assert!(reason.starts_with("arguments were not valid JSON:"), "{reason}");
}

#[test]
fn a_tool_that_refuses_its_own_arguments_says_why() {
    let fixtures = Fixtures::with(Probe::new("probe").rejecting("path is required"));
    let Ok(ToolCallValidation::Failure(reason)) =
        block_on(validate_tool_call(&fixtures.machine(), &[], &call("probe", "{}")))
    else {
        panic!("expected a failure");
    };
    assert_eq!(reason, "path is required");
}

/// A surface that keeps what it was shown.
#[derive(Default)]
struct Shown(Mutex<Vec<(bool, String)>>);

impl McpProgressSurface for Shown {
    fn show(&self, lifecycle: Option<&ToolLifecycleId>, text: &str) {
        self.0
            .lock()
            .expect("the surface outlives every line it is shown")
            .push((lifecycle.is_some(), text.to_owned()));
    }
}

fn progress(message: Option<&str>, done: f64, total: Option<f64>) -> Progress {
    Progress {
        progress: done,
        total,
        message: message.map(ToOwned::to_owned),
    }
}

#[test]
fn a_server_that_said_something_is_quoted() {
    assert_eq!(
        mcp_progress_label(&progress(Some("indexing the workspace"), 1.0, Some(4.0))),
        "indexing the workspace",
    );
}

#[test]
fn a_server_that_only_counted_is_counted_for() {
    assert_eq!(
        mcp_progress_label(&progress(None, 1.0, Some(4.0))),
        "MCP progress 1.00/4.00",
    );
    assert_eq!(mcp_progress_label(&progress(None, 1.5, None)), "MCP progress 1.50",);
}

#[test]
fn a_server_cannot_say_more_than_the_surface_has_room_for() {
    let said = "x".repeat(MAX_MCP_PROGRESS_WIDTH + 40);
    let shown = mcp_progress_label(&progress(Some(&said), 1.0, None));
    assert!(shown.len() <= MAX_MCP_PROGRESS_WIDTH, "{}", shown.len());
}

#[test]
fn progress_is_shown_against_the_row_the_call_is_streaming_into() {
    let surface = Shown::default();
    let lifecycle = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("c1").expect("a static call id"));

    McpProgressPublisher::new(&surface, Some(lifecycle)).report(&progress(Some("half way"), 2.0, Some(4.0)));
    McpProgressPublisher::new(&surface, None).report(&progress(None, 3.0, Some(4.0)));

    let shown = surface
        .0
        .lock()
        .expect("the surface outlives every line it is shown")
        .clone();
    assert_eq!(
        shown,
        vec![
            (true, "half way".to_owned()),
            (false, "MCP progress 3.00/4.00".to_owned()),
        ],
    );
}

fn dispatched(status: ToolStatus) -> DispatchOutcome {
    DispatchOutcome {
        status,
        content: "denied".to_owned(),
        durable_text: None,
        images: Vec::new(),
        output_fragments: Vec::new(),
        touched_paths: Vec::new(),
        memory: ToolResultMemory::inline(0, 0, false),
        status_detail: None,
        observations: None,
    }
}

/// A denial and an ordinary error both collapse to the same
/// [`ToolExecutionStatus::Failure`], so `status` alone cannot tell a
/// consumer which one happened -- `denied` is the only field that still
/// carries the difference once the call has returned.
#[test]
fn a_denied_call_is_still_a_denial_once_status_has_collapsed_it_to_failure() {
    let denied = execution_result_from_dispatch(dispatched(ToolStatus::Denied));
    let errored = execution_result_from_dispatch(dispatched(ToolStatus::Error));

    assert_eq!(denied.status, ToolExecutionStatus::Failure);
    assert_eq!(errored.status, ToolExecutionStatus::Failure);
    assert!(denied.denied, "a Denied dispatch must read back as denied");
    assert!(!errored.denied, "an ordinary error must not read back as denied");
}

#[test]
fn dispatched_images_reach_the_terminal_execution_result() {
    let mut outcome = dispatched(ToolStatus::Success);
    outcome.images.push(trogonai_harness_types::ToolImage {
        data: "AAEC/w==".to_owned(),
        mime_type: "image/png".to_owned(),
    });

    let result = execution_result_from_dispatch(outcome);

    assert_eq!(result.images.len(), 1);
    assert_eq!(result.images[0].data, "AAEC/w==");
    assert_eq!(result.images[0].mime_type, "image/png");
}

#[test]
fn dispatched_operational_observations_reach_execution_memory() {
    let mut outcome = dispatched(ToolStatus::Success);
    outcome.memory = ToolResultMemory::inline(4, 4, false).observing(trogonai_harness_types::ToolResultObservations {
        touched_paths: vec!["src/lib.rs".into()],
        coverage: Some(trogonai_harness_types::ReadCoverage::FileShown),
        read: None,
        usage: Some(ToolUsage {
            input_tokens: 7,
            output_tokens: 3,
            web_search_requests: 1,
        }),
        selected_dynamic_tool: None,
    });

    let result = execution_result_from_dispatch(outcome);
    let observations = result
        .tool_result_memory
        .as_ref()
        .and_then(ToolResultMemory::observations)
        .expect("typed observations");
    assert_eq!(observations.touched_paths, [std::path::PathBuf::from("src/lib.rs")]);
    assert_eq!(observations.usage.expect("usage").input_tokens, 7);
}
#[derive(Debug)]
struct RetainedProbe {
    call: ToolCall,
    session: SessionId,
    proof: trogonai_harness_contracts::mutation::ResolvedFileMutationTargets,
    preview: trogonai_harness_text::FileChangePreview<String>,
    commits: std::cell::Cell<u32>,
    contents: Option<(Option<String>, String)>,
}
#[async_trait(?Send)]
impl trogonai_harness_contracts::RetainedFileMutation for RetainedProbe {
    fn session_id(&self) -> &SessionId {
        &self.session
    }
    fn invocation(&self) -> AdmittedToolInvocation {
        AdmittedToolInvocation {
            turn_id: TurnId::new(1),
            input_bytes: std::num::NonZeroU64::new(self.call.arguments_json.len() as u64).unwrap(),
            max_result_bytes: std::num::NonZeroU64::new(4096).unwrap(),
            deadline: None,
        }
    }
    fn call(&self) -> &ToolCall {
        &self.call
    }
    fn proof(&self) -> &trogonai_harness_contracts::mutation::ResolvedFileMutationTargets {
        &self.proof
    }
    fn preview(&self) -> &trogonai_harness_text::FileChangePreview<String> {
        &self.preview
    }
    fn before_hash(&self) -> Option<trogonai_harness_types::ContentHash> {
        None
    }
    fn after_hash(&self) -> trogonai_harness_types::ContentHash {
        trogonai_harness_types::ContentHash::of(b"after")
    }
    fn contents(&self) -> Option<trogonai_harness_contracts::RetainedContents<'_>> {
        self.contents
            .as_ref()
            .map(|(before, after)| trogonai_harness_contracts::RetainedContents {
                before: before.as_deref(),
                after,
            })
    }
    async fn commit(
        &self,
        approver: &trogonai_harness_contracts::MutationApprover,
        _cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<ToolOutcome, ToolError> {
        assert_eq!(
            approver,
            &trogonai_harness_contracts::MutationApprover::PersonOnce,
            "the host is told who approved the change"
        );
        if self.commits.get() != 0 {
            return Err(ToolError::Denied("already committed".into()));
        }
        self.commits.set(1);
        Ok(ToolOutcome::text("retained write"))
    }
}

fn retained_invocation_scope(same_session: bool, same_turn: bool, same_budget: bool) {
    let input = MutationInput::Write {
        path: "note.txt".into(),
        content: "after".into(),
    };
    let proof = block_on(
        FileTargetPreparer::new(Arc::new(MemoryFileSystem::new().with_directory("/w")))
            .prepare(&trogonai_harness_workspace::WorkspaceRoot::new("/w").unwrap(), &input),
    )
    .unwrap();
    let preview = trogonai_harness_text::FileChangePreview::new(
        trogonai_harness_text::PreviewPath::new("note.txt".into(), 0, false).unwrap(),
        vec![trogonai_harness_text::PreviewRow::Addition {
            new_line: Some(1),
            text: "after".into(),
        }],
        trogonai_harness_text::PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .unwrap();
    let call = call("mutation", r#"{"path":"note.txt","content":"after"}"#);
    let retained = std::rc::Rc::new(RetainedProbe {
        call: call.clone(),
        session: SessionId::new("s1").unwrap(),
        proof,
        preview,
        commits: std::cell::Cell::new(0),
        contents: None,
    });
    assert_eq!(retained.session.as_str(), "s1");
    let mut fixtures = Fixtures::with(Probe::new("mutation").declaring_file_mutation());
    if !same_session {
        fixtures.context.session_id = SessionId::new("s2").unwrap();
    }
    let make_request = |turn, budget| {
        let authority = FileExecutionAuthorization::new(
            input.clone(),
            trogonai_harness_permissions::authorize_prepared(retained.proof.clone()),
        )
        .with_retained(RetainedMutation(retained.clone()));
        let mut request = ToolExecutionRequest::new(
            call.clone(),
            ToolExecutionAuthority::FileMutation(Box::new(authority)),
            &NOTHING_GRANTED,
            &[],
            budget,
        );
        request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(turn), call.id.clone()));
        request.mutation_approver = Some(trogonai_harness_contracts::MutationApprover::PersonOnce);
        request
    };
    let refused = block_on(execute_authorized(
        &fixtures.machine(),
        make_request(if same_turn { 1 } else { 2 }, if same_budget { 4096 } else { 1024 }),
    ))
    .unwrap();
    assert_eq!(
        refused.status,
        ToolExecutionStatus::Failure,
        "a different invocation must not consume the retained authority"
    );
    assert_eq!(
        retained.commits.get(),
        0,
        "the original retained effect must stay unconsumed"
    );
    fixtures.context.session_id = SessionId::new("s1").unwrap();
    let original = block_on(execute_authorized(&fixtures.machine(), make_request(1, 4096))).unwrap();
    assert_eq!(original.status, ToolExecutionStatus::Success);
    assert_eq!(retained.commits.get(), 1);
    let replay = block_on(execute_authorized(&fixtures.machine(), make_request(1, 4096))).unwrap();
    assert_eq!(replay.status, ToolExecutionStatus::Failure);
    assert_eq!(retained.commits.get(), 1);
}
#[test]
fn retained_mutation_authority_cannot_cross_sessions() {
    retained_invocation_scope(false, true, true);
}
#[test]
fn retained_mutation_authority_cannot_cross_turns() {
    retained_invocation_scope(true, false, true);
}
#[test]
fn retained_mutation_authority_cannot_change_result_budget() {
    retained_invocation_scope(true, true, false);
}

/// Commits one retained write of `after` over `before` through the shared
/// runtime, with the lease holding its contents only when `held`.
fn commit_retained_write(before: Option<&str>, after: &str, held: bool) -> (ToolExecutionResult, u32) {
    let input = MutationInput::Write {
        path: "note.txt".into(),
        content: after.into(),
    };
    let mut files = MemoryFileSystem::new().with_directory("/w");
    if let Some(before) = before {
        files = files.with_file("/w/note.txt", before);
    }
    let proof = block_on(
        FileTargetPreparer::new(Arc::new(files))
            .prepare(&trogonai_harness_workspace::WorkspaceRoot::new("/w").unwrap(), &input),
    )
    .unwrap();
    let preview = trogonai_harness_text::FileChangePreview::new(
        trogonai_harness_text::PreviewPath::new("note.txt".into(), 0, false).unwrap(),
        vec![trogonai_harness_text::PreviewRow::Addition {
            new_line: Some(1),
            // A preview row is one escaped line, without its newline.
            text: after.trim_end_matches('\n').into(),
        }],
        trogonai_harness_text::PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .unwrap();
    let arguments = serde_json::json!({"path": "note.txt", "content": after}).to_string();
    let call = call("mutation", &arguments);
    let retained = std::rc::Rc::new(RetainedProbe {
        call: call.clone(),
        session: SessionId::new("s1").unwrap(),
        proof,
        preview,
        commits: std::cell::Cell::new(0),
        contents: held.then(|| (before.map(str::to_owned), after.to_owned())),
    });
    let mut fixtures = Fixtures::with(Probe::new("mutation").declaring_file_mutation());
    fixtures.context.session_id = SessionId::new("s1").unwrap();
    let authority = FileExecutionAuthorization::new(
        input,
        trogonai_harness_permissions::authorize_prepared(retained.proof.clone()),
    )
    .with_retained(RetainedMutation(retained.clone()));
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::FileMutation(Box::new(authority)),
        &NOTHING_GRANTED,
        &[],
        4096,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id.clone()));
    request.mutation_approver = Some(trogonai_harness_contracts::MutationApprover::PersonOnce);
    let result = block_on(execute_authorized(&fixtures.machine(), request)).unwrap();
    (result, retained.commits.get())
}

#[test]
fn a_retained_commit_is_reported_and_tracked_like_a_native_one() {
    let (result, commits) = commit_retained_write(Some("before\n"), "after\n", true);

    assert_eq!(commits, 1);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(result.model_output, "wrote note.txt (6 bytes)");
    assert!(result.prepared_result_memory.is_some());
    let handoff = result
        .committed_file_handoff
        .expect("a committed change is handed to the change tracker");
    assert_eq!(handoff.tracker.raw_path, "/w/note.txt");
    assert_eq!(handoff.tracker.previous_content.as_deref(), Some("before\n"));
    assert_eq!(
        handoff.full_view().map(|view| view.after_content.as_str()),
        Some("after\n")
    );
}

#[test]
fn a_host_tool_named_edit_declaring_an_edit_is_prepared_previewed_and_committed() {
    let registry = host_edit_registry();
    let root = trogonai_harness_workspace::WorkspaceRoot::new("/w").unwrap();
    let files = MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/note.txt", "before\n");
    let call = call(
        "edit",
        r#"{"path":"note.txt","old_string":"before\n","new_string":"after\n"}"#,
    );

    let prepared = block_on(trogonai_harness_tooling::prepare_file_mutation_call(
        &registry,
        &FileTargetPreparer::new(Arc::new(files.clone())),
        &root,
        &call,
    ))
    .expect("the host declaration prepares as an edit");
    assert!(matches!(prepared.input(), MutationInput::Edit { .. }));

    let policy = trogonai_harness_permissions::authorize_prepared(prepared.targets().clone());
    let change = block_on(trogonai_harness_tooling::approved_change(
        &files,
        prepared.input(),
        &policy,
    ))
    .expect("the edit can be previewed");
    let previewed = trogonai_harness_tooling::prepared_mutation(
        &change,
        trogonai_harness_tooling::MutationBinding::new(call.id.as_str(), &call.arguments_json),
        prepared.input(),
        policy.clone(),
    )
    .expect("the preview fits");
    assert_eq!(previewed.display_path(), "note.txt");
    assert_eq!(previewed.after_content(), "after\n");

    let retained = std::rc::Rc::new(RetainedProbe {
        call: call.clone(),
        session: SessionId::new("s1").unwrap(),
        proof: prepared.targets().clone(),
        preview: previewed.preview().clone(),
        commits: std::cell::Cell::new(0),
        contents: Some((Some("before\n".to_owned()), "after\n".to_owned())),
    });
    let fixtures = Fixtures::with_registry(registry);
    let authority = FileExecutionAuthorization::new(prepared.input().clone(), policy)
        .with_retained(RetainedMutation(retained.clone()));
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::FileMutation(Box::new(authority)),
        &NOTHING_GRANTED,
        &[],
        4096,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id.clone()));
    request.mutation_approver = Some(trogonai_harness_contracts::MutationApprover::PersonOnce);

    let result = block_on(execute_authorized(&fixtures.machine(), request)).unwrap();

    assert_eq!(retained.commits.get(), 1);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(result.model_output, "edited note.txt (6 bytes)");
    assert!(result.committed_file_handoff.is_some());
}

#[test]
fn a_name_without_a_mutation_declaration_cannot_use_mutation_authority() {
    let input = MutationInput::Write {
        path: "note.txt".into(),
        content: "after".into(),
    };
    let proof = block_on(
        FileTargetPreparer::new(Arc::new(MemoryFileSystem::new().with_directory("/w")))
            .prepare(&trogonai_harness_workspace::WorkspaceRoot::new("/w").unwrap(), &input),
    )
    .unwrap();
    let call = call("write_file", r#"{"path":"note.txt","content":"after"}"#);
    let retained = std::rc::Rc::new(RetainedProbe {
        call: call.clone(),
        session: SessionId::new("s1").unwrap(),
        proof: proof.clone(),
        preview: trogonai_harness_text::FileChangePreview::new(
            trogonai_harness_text::PreviewPath::new("note.txt".into(), 0, false).unwrap(),
            vec![trogonai_harness_text::PreviewRow::Addition {
                new_line: Some(1),
                text: "after".into(),
            }],
            trogonai_harness_text::PreviewSummary {
                additions: 1,
                deletions: 0,
                truncated: false,
            },
        )
        .unwrap(),
        commits: std::cell::Cell::new(0),
        contents: None,
    });
    let fixtures = Fixtures::with(Probe::new("write_file"));
    let authority = FileExecutionAuthorization::new(input, trogonai_harness_permissions::authorize_prepared(proof))
        .with_retained(RetainedMutation(retained.clone()));
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::FileMutation(Box::new(authority)),
        &NOTHING_GRANTED,
        &[],
        4096,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id.clone()));
    request.mutation_approver = Some(trogonai_harness_contracts::MutationApprover::PersonOnce);

    let result = block_on(execute_authorized(&fixtures.machine(), request));

    assert!(matches!(result, Err(ToolRunError::Failed(reason)) if reason == INVALID_MUTATION_AUTHORITY));
    assert_eq!(retained.commits.get(), 0);
}

#[test]
fn a_retained_commit_that_changes_nothing_says_so() {
    let (result, commits) = commit_retained_write(Some("same\n"), "same\n", true);

    assert_eq!(commits, 1, "the host still settles the lease it staged");
    assert_eq!(
        result.model_output,
        "No changes to note.txt; it already contains the requested content"
    );
    assert!(result.committed_file_handoff.is_none());
}

#[test]
fn a_lease_without_its_contents_is_reported_in_the_hosts_words() {
    let (result, commits) = commit_retained_write(None, "after\n", false);

    assert_eq!(commits, 1);
    assert_eq!(result.model_output, "retained write");
    assert!(result.committed_file_handoff.is_none());
}

/// Code mode: a model-written program whose MCP calls run through this
/// turn's dispatcher. The sandbox is the memory host's scripted one, so each
/// test states exactly which calls the program makes.
mod script_run_tests;

/// An MCP runtime that keeps the idempotency key each call arrived with.
#[derive(Default)]
struct KeyRecording(Mutex<Vec<String>>);

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for KeyRecording {
    async fn call(&self, _name: &str, _arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        unreachable!("a tool calls through call_with_meta")
    }

    async fn call_with_meta(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: Access<'_>,
        meta: trogonai_harness_mcp::runtime::CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        self.0
            .lock()
            .expect("not poisoned")
            .push(meta.idempotency_key.expect("every MCP call has a key").to_owned());
        Ok(Some(CallResult {
            model_output: "mcp ok".to_owned(),
            ..CallResult::default()
        }))
    }
}

/// Runs the MCP call `c1` as turn `turn` of the session and returns the key its server saw.
fn mcp_key_in_turn(fixtures: &Fixtures, keys: &KeyRecording, turn: u64) -> String {
    mcp_key_on(&fixtures.machine(), keys, turn)
}

/// Runs the MCP call `c1` on `machine` as turn `turn` and returns the key its server saw.
fn mcp_key_on(machine: &ToolMachine<'_>, keys: &KeyRecording, turn: u64) -> String {
    let advertised = ["mcp_fs_read".to_owned()];
    let call = call("mcp_fs_read", "{}");
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &advertised,
        8_000,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(turn), call.id));
    let result = block_on(execute_authorized(machine, request)).expect("a result");
    assert_eq!(result.model_output, "mcp ok");
    keys.0
        .lock()
        .expect("not poisoned")
        .last()
        .expect("the call reached the server")
        .clone()
}

#[test]
fn an_mcp_call_in_a_later_turn_with_the_same_call_id_gets_another_idempotency_key() {
    let mut fixtures = Fixtures::new();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);

    let first_turn = mcp_key_in_turn(&fixtures, &keys, 1);
    let retried = mcp_key_in_turn(&fixtures, &keys, 1);
    let second_turn = mcp_key_in_turn(&fixtures, &keys, 2);

    assert_eq!(first_turn, retried, "a rerun of the same call keeps its key");
    assert_ne!(
        first_turn, second_turn,
        "the same call id in the next turn is another call"
    );
}

/// The key the MCP call `c1` of child `child`'s turn for `work` reaches its server with.
///
/// Every child turn runs as [`crate::subagent_adapter::CHILD_TURN_ID`] on its parent's tool
/// context, in this one process.
fn child_mcp_key(fixtures: &Fixtures, keys: &KeyRecording, child: &str, work: &str) -> String {
    let turn = trogonai_harness_tooling::mcp_registry::ChildTurn::new(
        SessionId::new(child).expect("child id"),
        trogonai_harness_types::WorkId::new(work).expect("work id"),
    );
    let machine = ToolMachine {
        turn_source: crate::subagent_adapter::CHILD_TURN_SOURCE,
        subagent: Some(ChildCalls {
            ordinal: std::num::NonZeroU64::MIN,
            turn: Some(&turn),
        }),
        ..fixtures.machine()
    };
    mcp_key_on(&machine, keys, crate::subagent_adapter::CHILD_TURN_ID.get())
}

#[test]
fn two_child_turns_that_reuse_a_call_id_in_one_run_get_distinct_mcp_keys() {
    let mut fixtures = Fixtures::new();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);

    let first = child_mcp_key(&fixtures, &keys, "child-a", "work-1");
    let rerun = child_mcp_key(&fixtures, &keys, "child-a", "work-1");
    let next_turn = child_mcp_key(&fixtures, &keys, "child-a", "work-2");
    let other_child = child_mcp_key(&fixtures, &keys, "child-b", "work-1");
    let parent = mcp_key_in_turn(&fixtures, &keys, crate::subagent_adapter::CHILD_TURN_ID.get());

    assert_eq!(first, rerun, "a rerun of one child call keeps its key");
    assert_ne!(first, next_turn, "the child's next turn is another call");
    assert_ne!(first, other_child, "another child's turn is another call");
    assert_ne!(first, parent, "the parent's turn with the same number is another call");
}
