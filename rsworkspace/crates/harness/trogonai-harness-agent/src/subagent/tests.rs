use std::cell::RefCell;

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ExecutionMemory, ToolExecutionStep, ToolName, ToolResultMemory,
    ToolStatus, UserTurn,
};

use super::*;

/// What the model asked a child to do, as far as these tests care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Start,
    Inspect,
}

/// A host that answers however the test told it to.
struct Manager {
    admits: Result<bool, ()>,
    issues: Result<u64, ()>,
    runs: Result<String, ()>,
    seen: RefCell<Vec<u64>>,
}

impl Manager {
    fn new() -> Self {
        Self {
            admits: Ok(true),
            issues: Ok(9),
            runs: Ok(outcome(&issued_id("q-call", 9), true)),
            seen: RefCell::new(Vec::new()),
        }
    }

    fn refusing() -> Self {
        Self {
            admits: Ok(false),
            ..Self::new()
        }
    }

    fn answering(body: &str) -> Self {
        Self {
            runs: Ok(body.to_owned()),
            ..Self::new()
        }
    }

    fn epoch_it_ran_under(&self) -> Option<u64> {
        self.seen.borrow().first().copied()
    }
}

impl SubagentHost for Manager {
    type Command = Ask;

    fn admit_model_command(
        &self,
        _command: &Ask,
        _caller: &SubagentId,
        _mode: PermissionMode,
    ) -> Result<bool, SubagentHostError> {
        self.admits
            .map_err(|()| SubagentHostError::new("the manager is not answering"))
    }

    fn is_inspection(&self, command: &Ask) -> bool {
        *command == Ask::Inspect
    }

    fn issue_operation_identity(
        &self,
        _invocation_id: &ToolCallId,
        _source: OperationSource,
    ) -> Result<u64, SubagentHostError> {
        self.issues
            .map_err(|()| SubagentHostError::new("the manager issued nothing"))
    }

    fn execute(&self, _command: &Ask, run: &SubagentRun<'_>) -> Result<String, SubagentHostError> {
        self.seen.borrow_mut().push(run.identity_epoch);
        self.runs
            .clone()
            .map_err(|()| SubagentHostError::new("the manager could not run it"))
    }
}

/// Everything a test runs a command against.
struct Fixtures {
    clock: FixedClock,
    model: ModelId,
    language: ConversationLanguage,
    caller: SubagentId,
    messages: Vec<Message>,
    history: Vec<HistoryTurn>,
}

impl Fixtures {
    fn new() -> Self {
        Self {
            clock: FixedClock::new(),
            model: ModelId::new("anthropic/claude-opus-4").expect("a static model slug"),
            language: ConversationLanguage::new("en").expect("a static language tag"),
            caller: SubagentId::new("parent").expect("a static subagent name"),
            messages: Vec::new(),
            history: Vec::new(),
        }
    }

    fn machine<'a>(&'a self, host: Option<&'a Manager>) -> SubagentMachine<'a, Manager> {
        SubagentMachine {
            host,
            caller: Some(&self.caller),
            permission_mode: PermissionMode::Auto,
            current_turn_messages: &self.messages,
            history: &self.history,
            root_user_context: None,
            defaults: SubagentDefaults {
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: &self.model,
                effort: ReasoningEffort::Auto,
                fast_mode: false,
                conversation_language: &self.language,
            },
            max_result_bytes: 4096,
            clock: &self.clock,
        }
    }
}

fn call_id(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("a static call identifier")
}

fn issued_id(invocation_id: &str, epoch: u64) -> String {
    BoundOperationId::issued(invocation_id, OperationSource::Model, epoch).to_string()
}

fn outcome(operation_id: &str, ok: bool) -> String {
    format!(
        r#"{{"ok":{ok},"operation_id":"{operation_id}","child_id":null,"status":"done","error_code":null,"retryable":false,"requested":null,"cursor":null}}"#
    )
}

fn subagent_call(id: &str) -> ToolCall {
    ToolCall::local(
        call_id(id),
        ToolName::new(SUBAGENT_TOOL_NAME).expect("a static tool name"),
        "{}".to_owned(),
    )
}

fn asked(call: ToolCall) -> Message {
    Message::assistant(None, vec![call])
}

fn answered(id: &str, content: String, status: ToolStatus) -> Message {
    Message::ToolResult {
        tool_call_id: call_id(id),
        tool_name: ToolName::new(SUBAGENT_TOOL_NAME).expect("a static tool name"),
        content,
        status,
        memory: None,
        created_at: None,
    }
}

fn persisted(id: &str, output: String, status: PersistedToolStatus) -> PersistedToolResult {
    PersistedToolResult::new(
        call_id(id),
        ToolName::new(SUBAGENT_TOOL_NAME).expect("a static tool name"),
        status,
        output,
    )
}

fn turn(step: ToolExecutionStep) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("do the thing"),
        assistant: "done".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![step],
            files: Vec::new(),
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))
}

fn run(fixtures: &Fixtures, host: &Manager) -> Result<SubagentAnswer, SubagentRejection> {
    execute_subagent_provider(&fixtures.machine(Some(host)), &Ask::Start, &call_id("q-call"))
}

#[test]
fn a_command_the_host_admits_runs_under_a_freshly_issued_epoch() {
    let fixtures = Fixtures::new();
    let host = Manager::new();

    let answer = run(&fixtures, &host).expect("the host admitted and ran it");

    assert_eq!(answer.status, SubagentStatus::Success);
    assert_eq!(host.epoch_it_ran_under(), Some(9));
}

#[test]
fn a_body_that_reports_a_refusal_is_read_as_a_failure() {
    let fixtures = Fixtures::new();
    let host = Manager::answering(&outcome(&issued_id("q-call", 9), false));

    let answer = run(&fixtures, &host).expect("the host still answered");

    assert_eq!(answer.status, SubagentStatus::Failure);
}

#[test]
fn a_process_managing_no_children_refuses_before_anything_else() {
    let fixtures = Fixtures::new();

    let rejection = execute_subagent_provider(&fixtures.machine(None), &Ask::Start, &call_id("q-call"))
        .expect_err("nothing can run a child here");

    assert_eq!(rejection.code, SubagentRejectionCode::HostUnavailable);
    assert_eq!(rejection.operation_id, "q-call");
    assert!(!rejection.retryable());
}

#[test]
fn a_caller_without_an_identity_cannot_ask_for_a_child() {
    let fixtures = Fixtures::new();
    let host = Manager::new();
    let mut machine = fixtures.machine(Some(&host));
    machine.caller = None;

    let rejection = execute_subagent_provider(&machine, &Ask::Start, &call_id("q-call"))
        .expect_err("there is nobody to run the child on behalf of");

    assert_eq!(rejection.code, SubagentRejectionCode::CallerUnavailable);
}

#[test]
fn a_command_the_host_does_not_admit_is_an_escalation() {
    let fixtures = Fixtures::new();
    let host = Manager::refusing();

    let rejection = run(&fixtures, &host).expect_err("the host said no");

    assert_eq!(rejection.code, SubagentRejectionCode::PermissionEscalation);
    assert!(!rejection.retryable());
    assert_eq!(host.epoch_it_ran_under(), None);
}

#[test]
fn a_host_that_cannot_decide_is_reported_as_worth_asking_again() {
    let fixtures = Fixtures::new();
    let host = Manager {
        admits: Err(()),
        ..Manager::new()
    };

    let rejection = run(&fixtures, &host).expect_err("the host did not answer");

    assert_eq!(rejection.code, SubagentRejectionCode::HostFailure);
    assert!(rejection.retryable());
}

#[test]
fn a_host_that_issues_no_identity_refuses_the_command() {
    let fixtures = Fixtures::new();
    let host = Manager {
        issues: Err(()),
        ..Manager::new()
    };

    let rejection = run(&fixtures, &host).expect_err("there is no epoch to run under");

    assert_eq!(rejection.code, SubagentRejectionCode::HostFailure);
}

#[test]
fn a_run_that_failed_is_reported_under_the_identity_it_was_issued() {
    let fixtures = Fixtures::new();
    let host = Manager {
        runs: Err(()),
        ..Manager::new()
    };

    let rejection = run(&fixtures, &host).expect_err("the host could not run it");

    assert_eq!(rejection.operation_id, issued_id("q-call", 9));
}

#[test]
fn an_inspection_that_failed_is_reported_under_the_call_that_asked() {
    let fixtures = Fixtures::new();
    let host = Manager {
        runs: Err(()),
        ..Manager::new()
    };

    let rejection = execute_subagent_provider(&fixtures.machine(Some(&host)), &Ask::Inspect, &call_id("q-call"))
        .expect_err("the host could not run it");

    assert_eq!(rejection.operation_id, "q-call");
    assert_eq!(host.epoch_it_ran_under(), Some(0));
}

#[test]
fn an_inspection_asks_for_no_identity_and_replays_nothing() {
    let mut fixtures = Fixtures::new();
    fixtures.messages = vec![
        asked(subagent_call("q-call")),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
    ];
    let host = Manager {
        issues: Err(()),
        ..Manager::new()
    };

    let answer = execute_subagent_provider(&fixtures.machine(Some(&host)), &Ask::Inspect, &call_id("q-call"))
        .expect("an inspection needs no identity");

    assert_eq!(answer.status, SubagentStatus::Success);
    assert_eq!(host.epoch_it_ran_under(), Some(0));
}

#[test]
fn a_call_the_turn_already_answered_runs_under_the_epoch_it_ran_under() {
    let mut fixtures = Fixtures::new();
    fixtures.messages = vec![
        asked(subagent_call("q-call")),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
    ];
    let host = Manager {
        issues: Err(()),
        ..Manager::new()
    };

    let answer = run(&fixtures, &host).expect("the epoch came from the transcript");

    assert_eq!(answer.status, SubagentStatus::Success);
    assert_eq!(host.epoch_it_ran_under(), Some(4));
}

#[test]
fn a_call_an_earlier_turn_answered_is_found_in_the_history() {
    let mut fixtures = Fixtures::new();
    fixtures.history = vec![turn(ToolExecutionStep::new(
        vec![subagent_call("q-call")],
        vec![persisted(
            "q-call",
            outcome(&issued_id("q-call", 4), true),
            PersistedToolStatus::Success,
        )],
    ))];

    assert_eq!(
        persisted_identity(&fixtures.messages, &fixtures.history, &call_id("q-call")),
        SubagentIdentity::Replay(4)
    );
}

#[test]
fn a_call_nothing_answered_has_no_identity_yet() {
    let fixtures = Fixtures::new();

    assert_eq!(
        persisted_identity(&fixtures.messages, &fixtures.history, &call_id("q-call")),
        SubagentIdentity::Absent
    );
}

#[test]
fn a_summary_hides_no_identity_because_it_records_no_calls() {
    let mut fixtures = Fixtures::new();
    fixtures.history = vec![HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
        "what came before",
        2,
        1,
    ))];

    assert_eq!(
        persisted_identity(&fixtures.messages, &fixtures.history, &call_id("q-call")),
        SubagentIdentity::Absent
    );
}

#[test]
fn a_result_with_no_call_before_it_is_not_a_record_of_anything() {
    let messages = vec![answered(
        "q-call",
        outcome(&issued_id("q-call", 4), true),
        ToolStatus::Success,
    )];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_call_asked_for_twice_is_a_transcript_nobody_can_read() {
    let messages = vec![
        Message::assistant(None, vec![subagent_call("q-call"), subagent_call("q-call")]),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_call_answered_twice_is_one_too() {
    let messages = vec![
        asked(subagent_call("q-call")),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_call_the_provider_ran_is_not_one_trogonai_can_replay() {
    let messages = vec![
        asked(ToolCall::provider_executed(
            call_id("q-call"),
            ToolName::new(SUBAGENT_TOOL_NAME).expect("a static tool name"),
            "{}".to_owned(),
            "done".to_owned(),
        )),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_call_whose_arguments_never_arrived_whole_is_not_replayable() {
    let messages = vec![
        asked(ToolCall::local(
            call_id("q-call"),
            ToolName::new(SUBAGENT_TOOL_NAME).expect("a static tool name"),
            "{\"partial\":".to_owned(),
        )),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Success),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_body_whose_verdict_disagrees_with_the_recorded_status_proves_nothing() {
    let messages = vec![
        asked(subagent_call("q-call")),
        answered("q-call", outcome(&issued_id("q-call", 4), true), ToolStatus::Error),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_body_that_is_missing_a_field_of_the_shape_proves_nothing() {
    let operation_id = issued_id("q-call", 4);
    let messages = vec![
        asked(subagent_call("q-call")),
        answered(
            "q-call",
            format!(r#"{{"ok":true,"operation_id":"{operation_id}"}}"#),
            ToolStatus::Success,
        ),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn an_identity_issued_for_some_other_call_proves_nothing() {
    let messages = vec![
        asked(subagent_call("q-call")),
        answered("q-call", outcome(&issued_id("z-call", 4), true), ToolStatus::Success),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn an_identity_no_manager_issued_proves_nothing() {
    let digest = BoundOperationId::issued("q-call", OperationSource::Model, 4);
    let messages = vec![
        asked(subagent_call("q-call")),
        answered(
            "q-call",
            outcome(&format!("trogonaiop:m:4:{}", digest.digest()), true),
            ToolStatus::Success,
        ),
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_result_the_provider_recorded_is_not_a_record_trogonai_wrote() {
    let mut result = persisted(
        "q-call",
        outcome(&issued_id("q-call", 4), true),
        PersistedToolStatus::Success,
    );
    result.provider_native = true;
    let history = vec![turn(ToolExecutionStep::new(
        vec![subagent_call("q-call")],
        vec![result],
    ))];

    assert_eq!(
        persisted_identity(&[], &history, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn a_recorded_call_nothing_answered_is_a_record_that_proves_nothing() {
    let history = vec![turn(ToolExecutionStep::new(vec![subagent_call("q-call")], Vec::new()))];

    assert_eq!(
        persisted_identity(&[], &history, &call_id("q-call")),
        SubagentIdentity::Corrupt
    );
}

#[test]
fn what_the_turn_now_running_says_answers_before_the_history_is_read() {
    let messages = vec![
        asked(subagent_call("q-call")),
        answered("q-call", outcome(&issued_id("q-call", 7), true), ToolStatus::Success),
    ];
    let history = vec![turn(ToolExecutionStep::new(
        vec![subagent_call("q-call")],
        vec![persisted(
            "q-call",
            outcome(&issued_id("q-call", 4), true),
            PersistedToolStatus::Success,
        )],
    ))];

    assert_eq!(
        persisted_identity(&messages, &history, &call_id("q-call")),
        SubagentIdentity::Replay(7)
    );
}

#[test]
fn a_run_carries_what_the_child_starts_from() {
    let fixtures = Fixtures::new();
    let machine = fixtures.machine(None);

    assert_eq!(machine.defaults.model.as_str(), "anthropic/claude-opus-4");
    assert_eq!(machine.defaults.conversation_language.as_str(), "en");
    assert!(!machine.defaults.fast_mode);
    assert_eq!(machine.max_result_bytes, 4096);
}

#[test]
fn the_memory_beside_a_result_says_nothing_about_which_epoch_it_ran_under() {
    let messages = vec![
        asked(subagent_call("q-call")),
        Message::ToolResult {
            tool_call_id: call_id("q-call"),
            tool_name: ToolName::new(SUBAGENT_TOOL_NAME).expect("a static tool name"),
            content: outcome(&issued_id("q-call", 4), true),
            status: ToolStatus::Success,
            memory: Some(ToolResultMemory::inline(64, 64, false)),
            created_at: None,
        },
    ];

    assert_eq!(
        current_turn_identity(&messages, &call_id("q-call")),
        SubagentIdentity::Replay(4)
    );
}
