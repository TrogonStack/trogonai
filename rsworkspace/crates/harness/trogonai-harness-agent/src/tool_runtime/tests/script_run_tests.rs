use std::sync::Mutex;

use trogonai_harness_contracts::{DenialReason, PermissionDecision, PermissionGate, ToolAdvertisement};
use trogonai_harness_host::memory::{ScriptedAction, ScriptedSandbox};
use trogonai_harness_host::{ScriptRequest, ScriptStopError, SearchDetail, ToolRequest, ToolSearch};
use trogonai_harness_tools::run_script::{RunScriptTool, ScriptReach};

use super::*;
use trogonai_harness_tooling::command_admission::PermissionOutcome;

/// Allows the program itself and asks a person about anything else,
/// keeping every name it was asked about.
#[derive(Default)]
pub(super) struct AsksForEverythingButTheScript(Mutex<Vec<String>>);

impl ToolAdvertisement for AsksForEverythingButTheScript {}

#[async_trait]
impl PermissionGate for AsksForEverythingButTheScript {
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        self.0
            .lock()
            .expect("the gate outlives the calls it judges")
            .push(spec.name.as_str().to_owned());
        if spec.name.as_str() == "run_script" {
            PermissionDecision::allow("the program was approved")
        } else {
            PermissionDecision::Ask {
                reason: "confirm the MCP call".into(),
                suggested_grants: Vec::new(),
            }
        }
    }
}

/// The script tool and one built-in under `gate`, with no sandbox.
fn script_tools(gate: Arc<dyn PermissionGate>) -> Fixtures {
    let mut fixtures = Fixtures::new()
        .reaching(Ok(Some(CallResult {
            model_output: r#"{"items":[1,2,3]}"#.to_owned(),
            ..CallResult::default()
        })))
        .admitting(Ok(ValidationResult::Valid));
    fixtures.dispatcher = Dispatcher::new(
        Registry::new()
            .with(Arc::new(RunScriptTool::for_mcp()))
            .and_then(|registry| registry.with(Arc::new(Probe::new("probe"))))
            .expect("a registry of two"),
        gate,
    );
    fixtures
}

pub(super) fn with_sandbox(mut fixtures: Fixtures, actions: Vec<ScriptedAction>) -> Fixtures {
    fixtures.context.host = fixtures
        .context
        .host
        .clone()
        .with_script_sandbox(Arc::new(ScriptedSandbox::new(actions)));
    fixtures
}

/// A sandbox playing `actions` under a gate that allows everything.
fn scripting(actions: Vec<ScriptedAction>) -> Fixtures {
    with_sandbox(script_tools(Arc::new(AllowAll)), actions)
}

pub(super) fn call_mcp(name: &str) -> ScriptedAction {
    call_mcp_with(name, "{}")
}

fn call_mcp_with(name: &str, arguments: &str) -> ScriptedAction {
    ScriptedAction::Call(ToolRequest::new(name, arguments))
}

fn run_script(fixtures: &Fixtures) -> ToolExecutionResult {
    block_on(execute_tool_call(
        &fixtures.machine(),
        &[],
        &NOTHING_GRANTED,
        call("run_script", r#"{"code":"return 1"}"#),
        8_000,
    ))
    .expect("a call on the ordinary authority always produces a result")
}

#[test]
fn a_script_returns_only_what_it_keeps_and_names_each_call() {
    let fixtures = scripting(vec![
        call_mcp("mcp__docs__list"),
        call_mcp("mcp__docs__list"),
        ScriptedAction::Return(r#"{"kept":2}"#.to_owned()),
    ]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(
        result.model_output,
        "{\"kept\":2}\n\n[run_script made 2 calls: mcp__docs__list ok, mcp__docs__list ok]"
    );
}

#[test]
fn a_script_receives_mcp_results_as_parsed_json() {
    let fixtures = scripting(vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers]);
    let result = run_script(&fixtures);
    assert!(
        result.model_output.starts_with(r#"[{"value":{"items":[1,2,3]}}]"#),
        "{}",
        result.model_output
    );
}

#[test]
fn a_script_cannot_call_a_builtin_tool() {
    let fixtures = scripting(vec![call_mcp("probe"), ScriptedAction::ReturnAnswers]);
    let result = run_script(&fixtures);
    assert!(
        result.model_output.contains("is a built-in tool"),
        "{}",
        result.model_output
    );
    assert!(result.model_output.ends_with("[run_script made 1 call: probe refused]"));
}

#[test]
fn an_inner_call_needing_approval_is_judged_by_the_turns_gate_and_refused() {
    let gate = Arc::new(AsksForEverythingButTheScript::default());
    let fixtures = with_sandbox(
        script_tools(Arc::clone(&gate) as Arc<dyn PermissionGate>),
        vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers],
    );
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Failure, "its only call was refused");
    assert!(
        result
            .model_output
            .ends_with("[run_script made 1 call: mcp__docs__list refused]"),
        "{}",
        result.model_output
    );
    let judged = gate.0.lock().expect("the gate outlives the run").clone();
    assert_eq!(judged, vec!["run_script", "mcp__docs__list"]);
}

#[test]
fn a_tool_the_runtime_does_not_publish_is_refused_to_the_script() {
    let mut fixtures = scripting(vec![call_mcp("mcp__docs__missing"), ScriptedAction::ReturnAnswers]);
    fixtures.admission = Some(Admitting(Ok(ValidationResult::NotAvailable)));
    let result = run_script(&fixtures);
    assert!(
        result
            .model_output
            .contains("is not an MCP tool this session can reach"),
        "{}",
        result.model_output
    );
}

#[test]
fn calls_a_script_holds_open_together_each_go_through_the_turns_dispatcher() {
    let fixtures = scripting(vec![
        ScriptedAction::Concurrently(vec![
            ToolRequest::new("mcp__docs__list", "{}"),
            ToolRequest::new("probe", "{}"),
            ToolRequest::new("mcp__docs__list", "{}"),
        ]),
        ScriptedAction::ReturnAnswers,
    ]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    let (answers, ledger) = result.model_output.split_once("\n\n").expect("a result and its ledger");
    // The program reads its answers in the order it asked, whatever
    // order the calls finished in.
    let answers: serde_json::Value = serde_json::from_str(answers).expect("JSON answers");
    assert_eq!(answers[0]["value"], serde_json::json!({"items": [1, 2, 3]}));
    assert!(
        answers[1]["refused"]
            .as_str()
            .is_some_and(|reason| reason.contains("is a built-in tool")),
        "{answers}"
    );
    assert_eq!(answers[2]["value"], serde_json::json!({"items": [1, 2, 3]}));
    assert!(ledger.starts_with("[run_script made 3 calls: "), "{ledger}");
    assert_eq!(ledger.matches("mcp__docs__list ok").count(), 2, "{ledger}");
    assert!(ledger.contains("probe refused"), "{ledger}");
}

#[test]
fn a_script_over_its_call_budget_with_calls_open_abandons_them() {
    let calls = (0..=crate::script_run::DEFAULT_CALL_BUDGET)
        .map(|_| ToolRequest::new("mcp__docs__list", "{}"))
        .collect();
    let fixtures = scripting(vec![ScriptedAction::Concurrently(calls), ScriptedAction::ReturnAnswers]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result.model_output,
        "the script made more than 20 tool calls and was stopped\n\n\
                 [run_script made 20 calls it stopped waiting for]"
    );
}

#[test]
fn a_program_reads_the_hosts_time_and_a_seed_derived_from_its_call() {
    let fixtures = scripting(vec![ScriptedAction::ReturnInputs]);
    let result = run_script(&fixtures);
    let inputs: serde_json::Value =
        serde_json::from_str(result.model_output.split("\n\n").next().expect("a result")).expect("JSON inputs");
    let expected = trogonai_harness_host::ScriptInputs::derived(fixtures.context.host.clock().now(), "c1");
    let started_at_ms = expected
        .started_at()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_millis();
    assert_eq!(inputs["startedAtMs"], serde_json::json!(started_at_ms));
    assert_eq!(inputs["seed"], serde_json::json!(expected.seed().to_string()));
}

/// A journal seam that keeps one run's record in memory, the way the
/// session journal keeps it in its open turn.
#[derive(Default)]
pub(super) struct Recorder(pub(super) std::cell::RefCell<Option<crate::portable_journal::ScriptRecord>>);

#[async_trait::async_trait(?Send)]
impl crate::script_run::ScriptReplayJournal for Recorder {
    async fn recorded(&self, call: &ToolCallId) -> Option<crate::portable_journal::ScriptRecord> {
        self.0.borrow().clone().filter(|record| record.start.call == *call)
    }

    async fn started(&self, start: crate::portable_journal::ScriptStart) {
        *self.0.borrow_mut() = Some(crate::portable_journal::ScriptRecord::started(start));
    }

    async fn answered(&self, answer: crate::portable_journal::ScriptAnswer) {
        if let Some(record) = self.0.borrow_mut().as_mut() {
            record.answers.push(crate::portable_journal::RecordedStep {
                ordinal: answer.ordinal,
                request: answer.request,
                answer: answer.answer,
            });
        }
    }

    async fn change_starting(
        &self,
        start: crate::portable_journal::ScriptChangeStart,
    ) -> Result<(), crate::script_run::ChangeNotRecordedError> {
        if let Some(record) = self.0.borrow_mut().as_mut() {
            record.changes.push(crate::portable_journal::RecordedChange {
                ordinal: start.ordinal,
                request: start.request,
                tool: start.tool,
                change: start.change,
                ending: None,
            });
        }
        Ok(())
    }

    async fn change_ended(&self, end: crate::portable_journal::ScriptChangeEnd) {
        let mut record = self.0.borrow_mut();
        let Some(record) = record.as_mut() else {
            return;
        };
        let Some(change) = record.changes.iter_mut().find(|change| change.ordinal == end.ordinal) else {
            return;
        };
        change.ending = Some(end.ending);
        record.answers.push(crate::portable_journal::RecordedStep {
            ordinal: end.ordinal,
            request: change.request,
            answer: end.answer,
        });
    }
}

impl Recorder {
    pub(super) fn ordinals(&self) -> Vec<u32> {
        self.0
            .borrow()
            .as_ref()
            .map(|record| record.answers.iter().map(|step| step.ordinal).collect())
            .unwrap_or_default()
    }
}

/// An MCP runtime that answers every call the same way and counts
/// how many calls reached it.
#[derive(Default)]
pub(super) struct Counting(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for Counting {
    async fn call(&self, _name: &str, _arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(CallResult {
            model_output: r#"{"items":[1,2,3]}"#.to_owned(),
            ..CallResult::default()
        }))
    }
}

impl Counting {
    pub(super) fn reached(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// A sandbox playing `actions`, with its MCP calls counted.
fn counted(actions: Vec<ScriptedAction>) -> (Fixtures, Arc<Counting>) {
    let mut fixtures = scripting(actions).listing();
    let counting = Arc::new(Counting::default());
    fixtures.dynamic_tools = Some(Arc::clone(&counting) as Arc<dyn DynamicToolCaller>);
    (fixtures, counting)
}

fn run_recorded(fixtures: &Fixtures, recorder: &Recorder) -> ToolExecutionResult {
    let mut machine = fixtures.machine();
    machine.script_replay = Some(recorder);
    block_on(execute_tool_call(
        &machine,
        &[],
        &NOTHING_GRANTED,
        call("run_script", r#"{"code":"return 1"}"#),
        8_000,
    ))
    .expect("a call on the ordinary authority always produces a result")
}

/// Two calls held open together, a lookup, then a call on its own.
fn mixed_program() -> Vec<ScriptedAction> {
    vec![
        ScriptedAction::Concurrently(vec![
            ToolRequest::new("mcp__docs__list", "{}"),
            ToolRequest::new("mcp__docs__get", r#"{"id":1}"#),
        ]),
        ScriptedAction::Ask(ScriptRequest::ListServers),
        call_mcp("mcp__docs__list"),
        ScriptedAction::ReturnAnswers,
    ]
}

#[test]
fn a_first_run_records_its_start_and_every_answer_it_was_given() {
    let (fixtures, counting) = counted(mixed_program());
    let recorder = Recorder::default();
    run_recorded(&fixtures, &recorder);
    assert_eq!(counting.reached(), 3);
    let record = recorder.0.borrow().clone().expect("a record");
    let started_at = fixtures
        .context
        .host
        .clock()
        .now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_millis();
    assert_eq!(u128::from(record.start.started_at_ms), started_at);
    let mut ordinals = recorder.ordinals();
    ordinals.sort_unstable();
    assert_eq!(ordinals, [0, 1, 2, 3]);
}

#[test]
fn a_rerun_answers_what_it_recorded_without_calling_the_tools_again() {
    let (fixtures, counting) = counted(mixed_program());
    let recorder = Recorder::default();
    let first = run_recorded(&fixtures, &recorder);
    let recorded = recorder.ordinals();

    let (fixtures, counting_again) = counted(mixed_program());
    let again = run_recorded(&fixtures, &recorder);
    assert_eq!(counting.reached(), 3);
    assert_eq!(counting_again.reached(), 0, "{}", again.model_output);
    let answers = |output: &str| output.split("\n\n").next().unwrap_or_default().to_owned();
    assert_eq!(answers(&again.model_output), answers(&first.model_output));
    assert!(
        again.model_output.contains("4 answered from the journal"),
        "{}",
        again.model_output
    );
    // Nothing new was recorded: every answer came from the record.
    assert_eq!(recorder.ordinals(), recorded);
}

#[test]
fn a_rerun_whose_program_asks_something_else_goes_live_from_there() {
    let (fixtures, _) = counted(vec![
        call_mcp("mcp__docs__list"),
        call_mcp("mcp__docs__list"),
        ScriptedAction::ReturnAnswers,
    ]);
    let recorder = Recorder::default();
    run_recorded(&fixtures, &recorder);

    let (fixtures, counting) = counted(vec![
        call_mcp("mcp__docs__list"),
        call_mcp_with("mcp__docs__list", r#"{"page":2}"#),
        ScriptedAction::ReturnAnswers,
    ]);
    let again = run_recorded(&fixtures, &recorder);
    // The first request matched its record; the second asked for a
    // different page, so it and everything after it ran live.
    assert_eq!(counting.reached(), 1);
    assert!(
        again.model_output.contains("1 answered from the journal"),
        "{}",
        again.model_output
    );
}

#[test]
fn a_rerun_past_the_end_of_its_record_finishes_live_and_records_the_rest() {
    let program = || {
        vec![
            call_mcp("mcp__docs__list"),
            call_mcp("mcp__docs__list"),
            call_mcp("mcp__docs__list"),
            ScriptedAction::ReturnAnswers,
        ]
    };
    let (fixtures, _) = counted(program());
    let recorder = Recorder::default();
    run_recorded(&fixtures, &recorder);
    // As if the first run had crashed after its first answer.
    if let Some(record) = recorder.0.borrow_mut().as_mut() {
        record.answers.truncate(1);
    }

    let (fixtures, counting) = counted(program());
    run_recorded(&fixtures, &recorder);
    assert_eq!(counting.reached(), 2);
    assert_eq!(recorder.ordinals(), [0, 1, 2]);
}

#[test]
fn a_script_over_its_call_budget_is_stopped() {
    let mut actions: Vec<ScriptedAction> = (0..=crate::script_run::DEFAULT_CALL_BUDGET)
        .map(|_| call_mcp("mcp__docs__list"))
        .collect();
    actions.push(ScriptedAction::ReturnAnswers);
    let fixtures = scripting(actions);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(
        result
            .model_output
            .starts_with("the script made more than 20 tool calls"),
        "{}",
        result.model_output
    );
}

#[test]
fn a_script_repeating_a_call_its_arguments_were_refused_for_is_stopped() {
    let mut actions: Vec<ScriptedAction> = (0..=crate::constants::REFUSED_SHAPE_LIMIT)
        .map(|index| call_mcp_with("mcp__docs__list", &format!(r#"{{"page":"{index}"}}"#)))
        .collect();
    actions.push(ScriptedAction::ReturnAnswers);
    let mut fixtures = scripting(actions);
    fixtures.admission = Some(Admitting(Ok(ValidationResult::Invalid(
        "page must be a number".to_owned(),
    ))));

    let result = run_script(&fixtures);

    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(
        result.model_output.starts_with(
            "the script called mcp__docs__list with arguments shaped like ones it was refused for 2 times"
        ),
        "{}",
        result.model_output
    );
    assert!(
        result
            .model_output
            .ends_with("[run_script made 2 calls: mcp__docs__list refused, mcp__docs__list refused]"),
        "{}",
        result.model_output
    );
}

#[test]
fn refusals_are_counted_per_argument_shape() {
    let actions = vec![
        call_mcp_with("mcp__docs__list", r#"{"page":"1"}"#),
        call_mcp_with("mcp__docs__list", r#"{"page":"2"}"#),
        call_mcp_with("mcp__docs__list", r#"{"page":1}"#),
        call_mcp_with("mcp__docs__list", r#"{"page":2}"#),
        ScriptedAction::ReturnAnswers,
    ];
    let mut fixtures = scripting(actions);
    fixtures.admission = Some(Admitting(Ok(ValidationResult::Invalid(
        "page must be positive".to_owned(),
    ))));

    let result = run_script(&fixtures);

    assert!(!result.model_output.contains("was stopped"), "{}", result.model_output);
    assert!(
        result.model_output.contains("[run_script made 4 calls"),
        "{}",
        result.model_output
    );
}

#[test]
fn calls_that_fail_when_they_run_are_not_counted_as_refused_arguments() {
    let mut actions: Vec<ScriptedAction> = (0..4)
        .map(|index| call_mcp_with("mcp__docs__list", &format!(r#"{{"page":{index}}}"#)))
        .collect();
    actions.push(ScriptedAction::ReturnAnswers);
    let fixtures = scripting(actions).reaching(Ok(Some(CallResult {
        model_output: "no such page".to_owned(),
        status: trogonai_harness_mcp::call_result::CallStatus::ToolFailure,
        ..CallResult::default()
    })));

    let result = run_script(&fixtures);

    assert!(!result.model_output.contains("was stopped"), "{}", result.model_output);
    assert!(
        result.model_output.contains("[run_script made 4 calls"),
        "{}",
        result.model_output
    );
}

#[test]
fn a_script_none_of_whose_calls_ran_fails() {
    let fixtures = scripting(vec![call_mcp("probe"), ScriptedAction::ReturnAnswers]);

    let result = run_script(&fixtures);

    assert_eq!(result.status, ToolExecutionStatus::Failure, "{}", result.model_output);
}

#[test]
fn a_script_with_one_call_that_ran_succeeds_past_its_refusals() {
    let fixtures = scripting(vec![
        call_mcp("probe"),
        call_mcp("mcp__docs__list"),
        ScriptedAction::ReturnAnswers,
    ]);

    let result = run_script(&fixtures);

    assert_eq!(result.status, ToolExecutionStatus::Success, "{}", result.model_output);
}

#[test]
fn a_script_that_throws_reports_why() {
    let fixtures = scripting(vec![ScriptedAction::Stop(ScriptStopError::Threw("boom".to_owned()))]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(result.model_output, "the script failed: boom");
}

#[test]
fn what_a_script_prints_follows_its_result_under_a_header_of_its_own() {
    let fixtures = scripting(vec![
        ScriptedAction::Print("listing docs".to_owned()),
        call_mcp("mcp__docs__list"),
        ScriptedAction::Print("kept 2".to_owned()),
        ScriptedAction::Return(r#"{"kept":2}"#.to_owned()),
    ]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert_eq!(
        result.model_output,
        "{\"kept\":2}\n\n[console]\nlisting docs\nkept 2\n\n[run_script made 1 call: mcp__docs__list ok]"
    );
}

#[test]
fn what_a_failing_script_printed_comes_back_with_why_it_failed() {
    let fixtures = scripting(vec![
        ScriptedAction::Print("about to parse".to_owned()),
        ScriptedAction::Stop(ScriptStopError::Threw("boom".to_owned())),
    ]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert_eq!(
        result.model_output,
        "the script failed: boom\n\n[console]\nabout to parse"
    );
}

#[test]
fn a_result_too_large_for_the_ceiling_gives_way_to_the_console_and_the_call_line() {
    let ceiling = 2048;
    let huge = serde_json::Value::String("x".repeat(50_000)).to_string();
    let mut fixtures = scripting(vec![
        call_mcp("mcp__docs__list"),
        ScriptedAction::Print("returning everything".to_owned()),
        ScriptedAction::Return(huge.clone()),
    ]);
    fixtures.dispatcher = fixtures
        .dispatcher
        .with_limit(trogonai_harness_tooling::limits::OutputLimit { max_bytes: ceiling });
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    let output = &result.model_output;
    assert!(output.len() <= ceiling, "{} bytes", output.len());
    assert!(output.starts_with("\"xxx"), "{output}");
    let notice = output.split("\n[result truncated: ").nth(1).expect("the cut says so");
    let shown: usize = notice
        .split(' ')
        .next()
        .and_then(|n| n.parse().ok())
        .expect("the notice names how much is shown");
    assert_eq!(
        output.find("\n[result truncated: "),
        Some(shown),
        "the notice names exactly the bytes shown"
    );
    assert!(notice.starts_with(&format!("{shown} of {} bytes shown", huge.len())));
    assert!(
        output.ends_with("\n\n[console]\nreturning everything\n\n[run_script made 1 call: mcp__docs__list ok]"),
        "{output}"
    );
}

#[test]
fn the_script_tool_is_unavailable_without_a_sandbox() {
    let result = run_script(&script_tools(Arc::new(AllowAll)));
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(
        result.model_output.contains("needs a script sandbox"),
        "{}",
        result.model_output
    );
}

#[test]
fn a_catalogue_lookup_is_refused_until_a_host_offers_one_and_is_not_a_call() {
    let fixtures = scripting(vec![
        ScriptedAction::Ask(ScriptRequest::SearchTools(ToolSearch {
            query: "issues".to_owned(),
            server: None,
            limit: 0,
            detail: SearchDetail::Description,
        })),
        ScriptedAction::ReturnAnswers,
    ]);
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(
        result.model_output.contains("cannot answer mcp.servers, mcp.search"),
        "{}",
        result.model_output
    );
    assert!(
        result.model_output.ends_with("[run_script made 1 lookup]"),
        "{}",
        result.model_output
    );
}

/// The answers a `ReturnAnswers` program returned, parsed.
pub(super) fn answers(result: &ToolExecutionResult) -> Vec<serde_json::Value> {
    let json = result
        .model_output
        .split("\n\n[run_script made")
        .next()
        .expect("split always yields a first part");
    serde_json::from_str(json).expect("the program returned JSON")
}

fn searching(query: &str, detail: SearchDetail) -> ScriptedAction {
    ScriptedAction::Ask(ScriptRequest::SearchTools(ToolSearch {
        query: query.to_owned(),
        server: None,
        limit: 0,
        detail,
    }))
}

#[test]
fn a_program_lists_the_servers_it_can_reach() {
    let fixtures = scripting(vec![
        ScriptedAction::Ask(ScriptRequest::ListServers),
        ScriptedAction::ReturnAnswers,
    ])
    .listing();
    let result = run_script(&fixtures);
    assert_eq!(
        answers(&result)[0]["value"],
        serde_json::json!([{"server": "docs", "description": "Team documents", "tools": 2}])
    );
    assert!(
        result.model_output.ends_with("[run_script made 1 lookup]"),
        "{}",
        result.model_output
    );
}

#[test]
fn a_search_says_as_much_as_its_detail_asks_for() {
    let fixtures = scripting(vec![
        searching("list", SearchDetail::Name),
        searching("list", SearchDetail::Description),
        searching("list", SearchDetail::Schema),
        ScriptedAction::ReturnAnswers,
    ])
    .listing();
    let found = answers(&run_script(&fixtures));
    assert_eq!(found[0]["value"], serde_json::json!([{"name": "mcp__docs__list"}]));
    assert_eq!(
        found[1]["value"],
        serde_json::json!([{
            "name": "mcp__docs__list",
            "server": "docs",
            "description": "list documents",
        }])
    );
    assert_eq!(
        found[2]["value"][0]["inputSchema"]["required"],
        serde_json::json!(["id"])
    );
}

#[test]
fn describing_a_tool_gives_its_schema_and_an_unknown_one_is_refused() {
    let fixtures = scripting(vec![
        ScriptedAction::Ask(ScriptRequest::DescribeTool("mcp__docs__get".to_owned())),
        ScriptedAction::Ask(ScriptRequest::DescribeTool("mcp__docs__nope".to_owned())),
        ScriptedAction::ReturnAnswers,
    ])
    .listing();
    let found = answers(&run_script(&fixtures));
    assert_eq!(found[0]["value"]["name"], "mcp__docs__get");
    assert_eq!(found[0]["value"]["inputSchema"]["type"], "object");
    assert!(
        found[1]["refused"]
            .as_str()
            .is_some_and(|message| message.contains("not an MCP tool")),
        "{found:?}"
    );
}

#[test]
fn lookups_past_their_budget_are_refused_without_stopping_the_program() {
    let mut actions: Vec<ScriptedAction> = (0..=crate::script_run::DEFAULT_LOOKUP_BUDGET)
        .map(|_| ScriptedAction::Ask(ScriptRequest::ListServers))
        .collect();
    actions.push(ScriptedAction::ReturnAnswers);
    let result = run_script(&scripting(actions).listing());
    assert_eq!(result.status, ToolExecutionStatus::Success);
    let found = answers(&result);
    assert!(found[19]["value"].is_array());
    assert!(
        found[20]["refused"]
            .as_str()
            .is_some_and(|message| message.contains("catalogue lookups")),
        "{found:?}"
    );
    assert!(
        result.model_output.ends_with("[run_script made 20 lookups]"),
        "{}",
        result.model_output
    );
}

#[test]
fn a_call_with_bad_arguments_is_refused_with_the_tools_schema() {
    let mut fixtures = scripting(vec![call_mcp("mcp__docs__get"), ScriptedAction::ReturnAnswers]).listing();
    fixtures.admission = Some(Admitting(Ok(ValidationResult::Invalid("id is required".to_owned()))));
    let found = answers(&run_script(&fixtures));
    let refused = found[0]["refused"].as_str().expect("the call was refused");
    assert!(refused.starts_with("id is required"), "{refused}");
    assert!(refused.contains("Its input schema: {\"type\":\"object\""), "{refused}");
}

#[test]
fn a_call_to_an_unknown_tool_is_refused_with_the_closest_reachable_ones() {
    // The fixture directory matches its whole query against the name.
    for name in ["mcp.list", "#list"] {
        let mut fixtures = scripting(vec![call_mcp(name), ScriptedAction::ReturnAnswers]).listing();
        fixtures.admission = Some(Admitting(Ok(ValidationResult::NotAvailable)));
        let found = answers(&run_script(&fixtures));
        let refused = found[0]["refused"].as_str().expect("the call was refused");
        assert!(refused.starts_with(&format!("{name} is not an MCP tool")), "{refused}");
        assert!(refused.contains("Closest tools: mcp__docs__list."), "{refused}");
    }
}

#[test]
fn an_unknown_name_nothing_resembles_points_at_the_search() {
    let mut fixtures = scripting(vec![call_mcp("mcp_zebra_gallop"), ScriptedAction::ReturnAnswers]).listing();
    fixtures.admission = Some(Admitting(Ok(ValidationResult::NotAvailable)));
    let found = answers(&run_script(&fixtures));
    let refused = found[0]["refused"].as_str().expect("the call was refused");
    assert!(refused.ends_with("Find tools with mcp.search(words)."), "{refused}");
}

#[test]
fn an_unknown_name_without_a_catalogue_is_not_pointed_at_a_search_that_would_refuse() {
    for name in ["mcp_docs_missing", "#list"] {
        let mut fixtures = scripting(vec![call_mcp(name), ScriptedAction::ReturnAnswers]);
        fixtures.admission = Some(Admitting(Ok(ValidationResult::NotAvailable)));
        let found = answers(&run_script(&fixtures));
        let refused = found[0]["refused"].as_str().expect("the call was refused");
        assert!(refused.starts_with(&format!("{name} is not an MCP tool")), "{refused}");
        assert!(
            refused.ends_with("this host has no search to find one with."),
            "{refused}"
        );
        assert!(!refused.contains("mcp.search"), "{refused}");
    }
}

#[test]
fn a_script_that_returns_and_prints_nothing_is_told_so_without_inviting_a_repeat() {
    let result = run_script(&scripting(vec![
        call_mcp("mcp__docs__list"),
        ScriptedAction::Return("null".to_owned()),
    ]));
    assert_eq!(result.status, ToolExecutionStatus::Success);
    let told = &result.model_output;
    assert!(told.starts_with("null\n\n[The script returned no value"), "{told}");
    assert!(told.contains("do not repeat one that changed something"), "{told}");
    assert!(told.ends_with("[run_script made 1 call: mcp__docs__list ok]"), "{told}");
}

#[test]
fn a_script_that_did_nothing_at_all_is_not_told_about_calls() {
    let told = run_script(&scripting(vec![ScriptedAction::Return("null".to_owned())])).model_output;
    assert!(told.contains("The script returned no value"), "{told}");
    assert!(!told.contains("listed below"), "{told}");
}

#[test]
fn a_name_with_no_words_or_too_long_to_be_a_guess_is_not_searched_for() {
    for name in ["mcp".to_owned(), "mcp__".to_owned(), "list".repeat(100)] {
        let mut fixtures = scripting(vec![call_mcp(&name), ScriptedAction::ReturnAnswers]).listing();
        fixtures.admission = Some(Admitting(Ok(ValidationResult::NotAvailable)));
        let found = answers(&run_script(&fixtures));
        let refused = found[0]["refused"].as_str().expect("the call was refused");
        assert!(refused.ends_with("Find tools with mcp.search(words)."), "{refused}");
    }
}

#[test]
fn a_script_that_printed_is_not_told_it_returned_nothing() {
    let result = run_script(&scripting(vec![
        ScriptedAction::Print("seen".to_owned()),
        ScriptedAction::Return("null".to_owned()),
    ]));
    assert_eq!(result.model_output, "null\n\n[console]\nseen");
}

/// The turn's approver, answering every call the same way and keeping
/// the names it was asked about, and the generation of the live
/// authority each was asked under.
struct Approving {
    admits: bool,
    asked: Mutex<Vec<(String, Option<u64>)>>,
}

impl Approving {
    fn saying(admits: bool) -> Self {
        Self {
            admits,
            asked: Mutex::new(Vec::new()),
        }
    }

    fn asked(&self) -> Vec<(String, Option<u64>)> {
        self.asked.lock().expect("the approver outlives the run").clone()
    }
}

#[async_trait(?Send)]
impl crate::step_run::CallPermission for Approving {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        _change: &'grant crate::step_run::CallChange,
        authority: Option<&crate::runtime_deps::ResolvedLiveToolAuthority>,
        _revalidation: Option<&crate::tool_contracts::LivePermissionRevalidation<'grant>>,
        _review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        crate::tool_admission::PermissionRequestFailedError,
    > {
        self.asked.lock().expect("the approver outlives the run").push((
            call.name.as_str().to_owned(),
            authority.map(|resolved| resolved.authority.generation),
        ));
        Ok(if self.admits {
            PermissionOutcome::Admitted {
                authority: ToolExecutionAuthority::Ordinary,
                human_approval: trogonai_harness_tooling::command_admission::HumanApprovalProvenance::Once,
                feedback: None,
                auto_review: None,
            }
        } else {
            PermissionOutcome::Refused {
                denial: DenialReason::UserDenied,
                requirement: None,
                tool_failure: None,
                feedback: Some("not now".to_owned()),
                auto_review: None,
                rule: None,
            }
        })
    }
}

/// Allows the program, and refuses every MCP tool by a rule.
struct DeniesEveryMcpTool;

impl ToolAdvertisement for DeniesEveryMcpTool {}

#[async_trait]
impl PermissionGate for DeniesEveryMcpTool {
    async fn evaluate(
        &self,
        spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        if spec.name.as_str() == "run_script" {
            PermissionDecision::allow("the program was approved")
        } else {
            PermissionDecision::Deny {
                reason: "a rule denies it".into(),
                denial: DenialReason::PolicyDenied,
                rule: None,
            }
        }
    }
}

fn run_script_approved_by(
    fixtures: &Fixtures,
    approver: &dyn crate::step_run::CallPermission,
    authority: Option<&crate::runtime_deps::ResolvedLiveToolAuthority>,
) -> ToolExecutionResult {
    let mut machine = fixtures.machine();
    machine.approver = Some(crate::tool_contracts::NestedCallApprover {
        permission: approver,
        authority,
        changes: None,
    });
    block_on(execute_tool_call(
        &machine,
        &[],
        &NOTHING_GRANTED,
        call("run_script", r#"{"code":"return 1"}"#),
        8_000,
    ))
    .expect("a call on the ordinary authority always produces a result")
}

#[test]
fn a_program_call_the_turns_approver_admits_runs_where_the_gate_would_only_ask() {
    let fixtures = with_sandbox(
        script_tools(Arc::new(AsksForEverythingButTheScript::default())),
        vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers],
    );
    let approver = Approving::saying(true);
    let result = run_script_approved_by(&fixtures, &approver, None);
    assert!(
        result
            .model_output
            .ends_with("[run_script made 1 call: mcp__docs__list ok]"),
        "{}",
        result.model_output
    );
    assert_eq!(approver.asked(), [("mcp__docs__list".to_owned(), None)]);
}

#[test]
fn a_program_call_under_live_authority_is_asked_about_under_it() {
    let fixtures = with_sandbox(
        script_tools(Arc::new(AsksForEverythingButTheScript::default())),
        vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers],
    );
    let live = crate::runtime_deps::ResolvedLiveToolAuthority {
        authority: crate::tool_contracts::LiveToolAuthority::new(7, "root", PermissionMode::Ask),
        decision: crate::runtime_deps::LiveToolAuthorityDecision::Allow,
    };
    let approver = Approving::saying(true);
    let result = run_script_approved_by(&fixtures, &approver, Some(&live));
    assert!(
        result
            .model_output
            .ends_with("[run_script made 1 call: mcp__docs__list ok]"),
        "{}",
        result.model_output
    );
    assert_eq!(approver.asked(), [("mcp__docs__list".to_owned(), Some(7))]);
}

#[test]
fn a_program_call_the_approver_declines_is_refused_with_its_answer() {
    let fixtures = with_sandbox(
        script_tools(Arc::new(AsksForEverythingButTheScript::default())),
        vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers],
    );
    let result = run_script_approved_by(&fixtures, &Approving::saying(false), None);
    assert!(
        result.model_output.contains(r#"\"reason\":\"user_denied\""#)
            && result.model_output.contains("They said: not now"),
        "{}",
        result.model_output
    );
    assert!(
        result
            .model_output
            .ends_with("[run_script made 1 call: mcp__docs__list refused]")
    );
}

#[test]
fn a_rule_that_denies_still_wins_over_an_approval() {
    let fixtures = with_sandbox(
        script_tools(Arc::new(DeniesEveryMcpTool)),
        vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers],
    );
    let result = run_script_approved_by(&fixtures, &Approving::saying(true), None);
    assert!(
        result
            .model_output
            .ends_with("[run_script made 1 call: mcp__docs__list refused]"),
        "{}",
        result.model_output
    );
}

/// The script tool beside `probe` and an `lsp` tool answering from
/// `services`, over a workspace holding one source file.
fn with_language_servers(
    gate: Arc<dyn PermissionGate>,
    services: Arc<trogonai_harness_host::language_services::ScriptedLanguageServices>,
    actions: Vec<ScriptedAction>,
) -> Fixtures {
    let mut fixtures = script_tools(Arc::clone(&gate));
    let tools = Registry::new()
        .with(Arc::new(Probe::new("probe")))
        .and_then(|registry| {
            registry.with(Arc::new(trogonai_harness_tools::lsp::LspTool::new(
                services,
                Duration::from_secs(1),
            )))
        })
        .expect("a registry of two");
    let script = RunScriptTool::reaching(&ScriptReach::of(&tools, |_| true, true)).expect("lsp to call");
    fixtures.dispatcher = Dispatcher::new(tools.with(Arc::new(script)).expect("a registry of three"), gate);
    fixtures.context.host = memory_host(
        MemoryFileSystem::new()
            .with_file("/w/src/a.rs", "pub fn parse() {}\n")
            .with_file("/w/src/b.rs", "fn main() { parse(); }\n"),
    );
    with_sandbox(fixtures, actions)
}

fn call_lsp(arguments: &str) -> ScriptedAction {
    ScriptedAction::Call(ToolRequest::new("lsp", arguments))
}

const REFERENCES: &str = r#"{"operation":"references","path":"src/a.rs","line":1,"symbol":"parse","format":"json"}"#;

fn caller_of_parse() -> trogonai_harness_host::Navigation {
    trogonai_harness_host::Navigation::Locations {
        locations: vec![trogonai_harness_host::Location {
            path: PathBuf::from("/w/src/b.rs"),
            start: trogonai_harness_host::Position { line: 1, column: 13 },
            end: trogonai_harness_host::Position { line: 1, column: 18 },
        }],
        outside_workspace: 0,
    }
}

#[test]
fn a_program_can_call_lsp_references_and_return_a_summary() {
    let services = Arc::new(
        trogonai_harness_host::language_services::ScriptedLanguageServices::new().navigating(caller_of_parse()),
    );
    let fixtures = with_language_servers(
        Arc::new(AllowAll),
        Arc::clone(&services),
        vec![call_lsp(REFERENCES), ScriptedAction::ReturnAnswers],
    );

    let result = run_script(&fixtures);

    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(
        result.model_output.ends_with("[run_script made 1 call: lsp ok]"),
        "{}",
        result.model_output
    );
    let found = answers(&result);
    let location = &found[0]["value"]["locations"][0];
    assert_eq!(location["path"], "src/b.rs");
    assert_eq!(location["line"], 1);
    assert_eq!(location["column"], 13);
    assert_eq!(location["text"], "fn main() { parse(); }");
    assert_eq!(services.queries().len(), 1);
}

#[test]
fn a_program_still_cannot_call_a_builtin_that_changes_things() {
    /// A tool that claims a program may call it while not being read-only.
    struct Overclaims(ToolSpec);

    #[async_trait(?Send)]
    impl Tool for Overclaims {
        fn spec(&self) -> &ToolSpec {
            &self.0
        }
        fn script_callable(&self) -> bool {
            true
        }
        async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
            Ok(ToolOutcome::text("wrote"))
        }
    }

    let mut fixtures = scripting(vec![
        call_mcp("write_file"),
        call_mcp("probe"),
        ScriptedAction::ReturnAnswers,
    ]);
    let mut writes = Probe::new("write_file").spec;
    writes.risk = ToolRisk::Reversible;
    fixtures.dispatcher = Dispatcher::new(
        Registry::new()
            .with(Arc::new(RunScriptTool::for_mcp()))
            .and_then(|registry| registry.with(Arc::new(Overclaims(writes))))
            .and_then(|registry| registry.with(Arc::new(Probe::new("probe"))))
            .expect("a registry of three"),
        Arc::new(AllowAll),
    );

    let found = answers(&run_script(&fixtures));

    for refused in &found {
        let message = refused["refused"].as_str().expect("refused");
        assert!(message.contains("is a built-in tool a script cannot call"), "{message}");
    }
    assert_eq!(found.len(), 2);
}

#[test]
fn an_lsp_call_from_a_program_is_judged_by_the_turns_gate_like_a_direct_one() {
    let gate = Arc::new(AsksForEverythingButTheScript::default());
    let services = Arc::new(
        trogonai_harness_host::language_services::ScriptedLanguageServices::new().navigating(caller_of_parse()),
    );
    let fixtures = with_language_servers(
        Arc::clone(&gate) as Arc<dyn PermissionGate>,
        Arc::clone(&services),
        vec![call_lsp(REFERENCES), ScriptedAction::ReturnAnswers],
    );

    let result = run_script(&fixtures);

    assert!(
        result.model_output.ends_with("[run_script made 1 call: lsp refused]"),
        "{}",
        result.model_output
    );
    let judged = gate.0.lock().expect("the gate outlives the run").clone();
    assert_eq!(judged, vec!["run_script", "lsp"]);
    assert!(services.queries().is_empty(), "nothing was asked");
}

#[test]
fn code_mode_runs_with_language_servers_and_no_mcp_runtime() {
    let services = Arc::new(
        trogonai_harness_host::language_services::ScriptedLanguageServices::new().navigating(caller_of_parse()),
    );
    let mut fixtures = with_language_servers(
        Arc::new(AllowAll),
        services,
        vec![call_lsp(REFERENCES), ScriptedAction::ReturnAnswers],
    );
    fixtures.admission = None;
    fixtures.dynamic_tools = None;

    let result = run_script(&fixtures);

    assert_eq!(result.status, ToolExecutionStatus::Success, "{}", result.model_output);
    assert!(result.model_output.ends_with("lsp ok]"), "{}", result.model_output);
}

#[test]
fn a_session_without_language_servers_says_so_when_a_program_calls_lsp() {
    let fixtures = scripting(vec![call_lsp(REFERENCES), ScriptedAction::ReturnAnswers]);

    let found = answers(&run_script(&fixtures));

    let refused = found[0]["refused"].as_str().expect("refused");
    assert!(refused.contains("no language servers configured"), "{refused}");
}

#[test]
fn the_script_tool_is_unavailable_without_an_mcp_runtime() {
    let mut fixtures = scripting(Vec::new());
    fixtures.admission = None;
    let result = run_script(&fixtures);
    assert_eq!(result.status, ToolExecutionStatus::Failure);
    assert!(
        result.model_output.contains("needs an MCP runtime"),
        "{}",
        result.model_output
    );
}

/// Runs one program that makes an MCP call, as turn `turn`, and returns the key its server saw.
fn script_mcp_key_in_turn(turn: u64) -> String {
    let mut fixtures = scripting(vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers]).listing();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);
    let call = call("run_script", r#"{"code":"return 1"}"#);
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(turn), call.id));
    block_on(execute_authorized(&fixtures.machine(), request)).expect("a result");
    let keys = keys.0.lock().expect("not poisoned");
    assert_eq!(keys.len(), 1, "the program's one MCP call reached the server");
    keys[0].clone()
}

#[test]
fn a_programs_mcp_call_in_a_later_turn_gets_another_idempotency_key() {
    // The program's calls are named after the call that runs it, which a provider that numbers ids
    // per response reuses every turn.
    let first = script_mcp_key_in_turn(1);
    assert_eq!(first, script_mcp_key_in_turn(1), "a rerun keeps its key");
    assert_ne!(first, script_mcp_key_in_turn(2));
}

/// The key the server sees for the program's one MCP call, run in turn 1 numbered by `source`.
fn script_mcp_key_from(source: trogonai_harness_types::TurnSource) -> String {
    script_mcp_key_in(source, None)
}

/// The key the server sees for the program's one MCP call, run in turn 1 numbered by `source`,
/// by the child `child` when there is one.
fn script_mcp_key_in(
    source: trogonai_harness_types::TurnSource,
    child: Option<&trogonai_harness_types::SessionId>,
) -> String {
    let mut fixtures = scripting(vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers]).listing();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);
    let call = call("run_script", r#"{"code":"return 1"}"#);
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id));
    let mut machine = fixtures.machine();
    machine.turn_source = source;
    machine.subagent = child.map(|session| ChildCalls {
        ordinal: std::num::NonZeroU64::MIN,
        session: Some(session),
    });
    block_on(execute_authorized(&machine, request)).expect("a result");
    let keys = keys.0.lock().expect("not poisoned");
    assert_eq!(keys.len(), 1, "the program's one MCP call reached the server");
    keys[0].clone()
}

#[test]
fn a_programs_mcp_call_in_a_child_turn_names_the_child() {
    let child = |id: &str| trogonai_harness_types::SessionId::new(id).expect("child id");
    let source = trogonai_harness_types::TurnSource::Durable;
    let first = script_mcp_key_in(source, Some(&child("child-a")));

    assert_eq!(
        first,
        script_mcp_key_in(source, Some(&child("child-a"))),
        "a rerun keeps its key"
    );
    assert_ne!(first, script_mcp_key_in(source, Some(&child("child-b"))));
    assert_ne!(
        first,
        script_mcp_key_in(source, None),
        "the parent's turn 1 is another call"
    );
}

#[test]
fn a_programs_mcp_key_names_the_run_only_when_the_turn_is_numbered_by_the_process() {
    // A turn the process numbered starts over after a restart, so the run is in the key; a
    // durable turn keeps its turn and call ids, and its recovery has to keep its key.
    let process = script_mcp_key_from(trogonai_harness_types::TurnSource::Process);
    let durable = script_mcp_key_from(trogonai_harness_types::TurnSource::Durable);
    assert_ne!(process, durable, "a process-numbered turn's key carries the run");
    assert_eq!(
        durable,
        script_mcp_key_from(trogonai_harness_types::TurnSource::Durable),
        "a durable rerun keeps its key"
    );
    assert_eq!(
        process,
        script_mcp_key_from(trogonai_harness_types::TurnSource::Process),
        "within one run a call keeps its key"
    );
}

#[test]
fn a_journaled_session_whose_turn_the_tracer_numbered_still_names_the_run() {
    // The recovery checkpoint's journal records a program's calls whatever numbered the turn, so
    // a journal being there says nothing about whether the turn's number survives a restart.
    let mut fixtures = scripting(vec![call_mcp("mcp__docs__list"), ScriptedAction::ReturnAnswers]).listing();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);
    let key_with = |source: trogonai_harness_types::TurnSource| {
        // A fresh journal each run: a shared one would replay the first run's program.
        let recorder = Recorder::default();
        let call = call("run_script", r#"{"code":"return 1"}"#);
        let mut request = ToolExecutionRequest::new(
            call.clone(),
            ToolExecutionAuthority::Ordinary,
            &NOTHING_GRANTED,
            &[],
            8_000,
        );
        request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id));
        let mut machine = fixtures.machine();
        machine.script_replay = Some(&recorder);
        machine.turn_source = source;
        block_on(execute_authorized(&machine, request)).expect("a result");
        keys.0
            .lock()
            .expect("not poisoned")
            .last()
            .expect("reached the server")
            .clone()
    };

    let process = key_with(trogonai_harness_types::TurnSource::Process);
    let durable = key_with(trogonai_harness_types::TurnSource::Durable);

    assert_ne!(process, durable, "the replay journal does not decide the nonce");
    assert_eq!(
        durable,
        script_mcp_key_from(trogonai_harness_types::TurnSource::Durable)
    );
    assert_eq!(
        process,
        script_mcp_key_from(trogonai_harness_types::TurnSource::Process)
    );
}

#[test]
fn a_plain_mcp_calls_key_names_the_run_only_when_the_turn_is_numbered_by_the_process() {
    let mut fixtures = Fixtures::new();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);
    let advertised = ["mcp_fs_read".to_owned()];
    let key_of = |source: trogonai_harness_types::TurnSource| {
        let call = call("mcp_fs_read", "{}");
        let mut request = ToolExecutionRequest::new(
            call.clone(),
            ToolExecutionAuthority::Ordinary,
            &NOTHING_GRANTED,
            &advertised,
            8_000,
        );
        request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id));
        let mut machine = fixtures.machine();
        machine.turn_source = source;
        block_on(execute_authorized(&machine, request)).expect("a result");
        keys.0
            .lock()
            .expect("not poisoned")
            .last()
            .expect("reached the server")
            .clone()
    };

    let process = key_of(trogonai_harness_types::TurnSource::Process);
    let durable = key_of(trogonai_harness_types::TurnSource::Durable);

    assert_ne!(process, durable, "a process-numbered turn's key carries the run");
    assert_eq!(
        durable,
        key_of(trogonai_harness_types::TurnSource::Durable),
        "a durable rerun keeps its key"
    );
}

/// The keys the server sees for each call of a program that makes `calls`, run as `c1` in a
/// durable turn 1 that holds `messages`.
fn script_mcp_keys(calls: &[(&str, &str)], messages: &[Message]) -> Vec<String> {
    let mut actions: Vec<_> = calls
        .iter()
        .map(|(name, arguments)| call_mcp_with(name, arguments))
        .collect();
    actions.push(ScriptedAction::ReturnAnswers);
    let mut fixtures = scripting(actions).listing();
    let keys = Arc::new(KeyRecording::default());
    fixtures.dynamic_tools = Some(Arc::clone(&keys) as Arc<dyn DynamicToolCaller>);
    run_durable_script(&fixtures, messages);
    let keys = keys.0.lock().expect("not poisoned").clone();
    assert_eq!(keys.len(), calls.len(), "every call reached the server");
    keys
}

/// Runs the script call `c1` in a durable turn 1 that holds `messages`.
fn run_durable_script(fixtures: &Fixtures, messages: &[Message]) -> ToolExecutionResult {
    let call = call("run_script", r#"{"code":"return 1"}"#);
    let mut request = ToolExecutionRequest::new(
        call.clone(),
        ToolExecutionAuthority::Ordinary,
        &NOTHING_GRANTED,
        &[],
        8_000,
    );
    request.lifecycle_id = Some(ToolLifecycleId::new(TurnId::new(1), call.id));
    request.current_turn_messages = messages;
    let mut machine = fixtures.machine();
    machine.turn_source = trogonai_harness_types::TurnSource::Durable;
    block_on(execute_authorized(&machine, request)).expect("a result")
}

/// A turn whose script call `c0`, the same script as `c1`, was interrupted.
fn interrupted_script() -> Vec<Message> {
    let mut interrupted = call("run_script", r#"{"code":"return 1"}"#);
    interrupted.id = ToolCallId::new("c0").expect("a call id");
    vec![
        Message::assistant(None, vec![interrupted.clone()]),
        Message::tool_result(
            interrupted.id,
            interrupted.name,
            trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
            ToolStatus::Error,
        ),
    ]
}

#[test]
fn a_programs_keys_name_every_call_up_to_theirs() {
    let (a, b, x) = (
        ("mcp__docs__list", r#"{"id":"a"}"#),
        ("mcp__docs__list", r#"{"id":"b"}"#),
        ("mcp__docs__list", r#"{"id":"x"}"#),
    );
    let first = script_mcp_keys(&[a, b, a], &[]);
    assert_eq!(first, script_mcp_keys(&[a, b, a], &[]), "a rerun keeps its keys");
    assert_ne!(first[0], first[2], "asking twice is two actions");

    for other in [[a, x, a], [x, b, a], [b, a, a]] {
        let keys = script_mcp_keys(&other, &[]);
        let same = other
            .iter()
            .zip([a, b, a])
            .take_while(|(new, old)| **new == *old)
            .count();
        assert_eq!(keys[..same], first[..same], "{other:?}");
        assert!(
            keys[same..].iter().all(|key| !first.contains(key)),
            "a program that left the first one's path sends none of its keys: {other:?}"
        );
    }
}

#[test]
fn a_repeated_script_draws_the_interrupted_scripts_random_values() {
    let fixtures = scripting(vec![ScriptedAction::ReturnInputs]);
    let seed = |messages: &[Message]| {
        let result = run_durable_script(&fixtures, messages);
        let inputs: serde_json::Value =
            serde_json::from_str(result.model_output.split("\n\n").next().expect("a result")).expect("JSON inputs");
        inputs["seed"].clone()
    };
    let derived = |id: &str| {
        let now = fixtures.context.host.clock().now();
        serde_json::json!(trogonai_harness_host::ScriptInputs::derived(now, id).seed().to_string())
    };
    assert_eq!(seed(&[]), derived("c1"));
    assert_eq!(seed(&interrupted_script()), derived("c0"));
}
