use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use super::*;
use crate::tool_contracts::ToolExecutionStatus;
use futures_executor::block_on;
use trogonai_harness_contracts::{
    CallPresentation, HostToolConcurrency, HostToolExecutionPolicy, HostToolReplayPolicy, PermissionTarget, Tool,
    ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_types::ToolActivityKind;

/// A future that is not ready for a fixed number of polls.
struct Yields(usize);

impl Future for Yields {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.0 == 0 {
            return Poll::Ready(());
        }
        self.0 -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// A tool that is nothing but whether it may run beside its peers.
struct Described {
    spec: ToolSpec,
    parallel: bool,
    activity_kind: ToolActivityKind,
}

impl Described {
    fn registered(name: &str, parallel: bool) -> Arc<dyn Tool> {
        Self::registered_with_kind(name, parallel, ToolActivityKind::Read)
    }

    fn registered_with_kind(name: &str, parallel: bool, activity_kind: ToolActivityKind) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: tool(name),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            parallel,
            activity_kind,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Described {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn runs_in_parallel(&self) -> bool {
        self.parallel
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(self.activity_kind)
    }
}

/// What one call of a test group does before it answers.
#[derive(Default)]
struct Plan {
    output: &'static str,
    error: Option<ToolRunError>,
    yields: usize,
    cancels: bool,
    side_effect: bool,
    /// Answers as a call the turn was cancelled out from under.
    answers_cancelled: bool,
}

struct Fixture {
    plans: Vec<Plan>,
    cancel: CancelToken,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

impl Fixture {
    fn new(plans: Vec<Plan>) -> Self {
        Self {
            plans,
            cancel: CancelToken::new(),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        }
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }
}

#[async_trait(?Send)]
impl ParallelToolRunner for Fixture {
    async fn execute(&self, _call: &ToolCall, index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
        let plan = &self.plans[index];
        Yields(plan.yields).await;
        if plan.cancels {
            self.cancel.cancel();
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        if let Some(error) = plan.error.clone() {
            return Err(error);
        }
        if plan.answers_cancelled {
            return Ok(ToolExecutionResult::cancelled());
        }
        let mut execution = ToolExecutionResult::success(plan.output);
        execution.finish_turn = plan.side_effect;
        Ok(execution)
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        format!("{} failed with {}", tool_name.as_str(), error.label())
    }
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a static tool name")
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        tool(name),
        "{}".to_owned(),
    )
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for one in [
        Described::registered("read_file", true),
        Described::registered("grep_files", true),
        Described::registered("file_info", true),
        Described::registered("exclusive_read", false),
        Described::registered("write_file", false),
        Described::registered("ask_user_question", false),
    ] {
        registry.register(one).expect("distinct names");
    }
    registry
}

fn reading_calls() -> Vec<ToolCall> {
    vec![
        call("first", "read_file"),
        call("second", "grep_files"),
        call("third", "file_info"),
    ]
}

fn output(attempt: &ParallelToolAttempt) -> &str {
    &attempt.completed().expect("a call that ran").execution.model_output
}

#[test]
fn a_call_runs_beside_its_peers_only_when_its_own_tool_says_so() {
    let registry = registry();

    assert!(runs_beside_peers(&registry, &call("c1", "read_file")));
    assert!(!runs_beside_peers(&registry, &call("c2", "write_file")));
    assert!(!runs_beside_peers(&registry, &call("c3", "ask_user_question")));
}

/// A tool served the way a component is: one at a time, with the effect
/// its host declares.
struct Served {
    spec: ToolSpec,
    policy: HostToolExecutionPolicy,
}

#[async_trait(?Send)]
impl Tool for Served {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn host_execution_policy(&self) -> Option<HostToolExecutionPolicy> {
        Some(self.policy)
    }

    fn runs_in_parallel(&self) -> bool {
        matches!(self.policy.concurrency(), HostToolConcurrency::BoundedRead(_))
    }

    fn parallel_capacity(&self) -> ToolConcurrencyCapacity {
        match self.policy.concurrency() {
            HostToolConcurrency::Serial => ToolConcurrencyCapacity::SERIAL,
            HostToolConcurrency::BoundedRead(capacity) => capacity,
        }
    }
}

fn served(name: &str, effect: HostToolEffect) -> Arc<dyn Tool> {
    Arc::new(Served {
        spec: ToolSpec {
            name: tool(name),
            description: String::new(),
            input_schema: serde_json::json!({}),
            permission_target: PermissionTarget::ToolName,
            risk: ToolRisk::ReadOnly,
            permission_category: None,
        },
        policy: HostToolExecutionPolicy::new(effect, HostToolConcurrency::Serial, HostToolReplayPolicy::Never)
            .expect("a serial policy"),
    })
}

fn bounded_served_read(name: &str, capacity: usize) -> Arc<dyn Tool> {
    let capacity = ToolConcurrencyCapacity::new(capacity).expect("a static capacity");
    Arc::new(Served {
        spec: ToolSpec {
            name: tool(name),
            description: String::new(),
            input_schema: serde_json::json!({}),
            permission_target: PermissionTarget::ToolName,
            risk: ToolRisk::ReadOnly,
            permission_category: None,
        },
        policy: HostToolExecutionPolicy::new(
            HostToolEffect::ReadOnly,
            HostToolConcurrency::BoundedRead(capacity),
            HostToolReplayPolicy::Idempotent,
        )
        .expect("a bounded read policy"),
    })
}

#[test]
fn a_served_tool_only_reads_when_its_host_declares_it_reads() {
    let mut registry = Registry::new();
    for one in [
        served("read_file", HostToolEffect::ReadOnly),
        served("write_file", HostToolEffect::Write),
        served("unclassified", HostToolEffect::Unknown),
        Described::registered("in_process", false),
    ] {
        registry.register(one).expect("distinct names");
    }

    assert!(only_reads(&registry, &call("c1", "read_file")));
    assert!(
        !runs_beside_peers(&registry, &call("c1", "read_file")),
        "reading only is not the same as running beside peers"
    );
    assert!(!only_reads(&registry, &call("c2", "write_file")));
    assert!(!only_reads(&registry, &call("c3", "unclassified")));
    assert!(!only_reads(&registry, &call("c4", "in_process")));
    assert!(!only_reads(&registry, &call("c5", "unknown")));
}

#[test]
fn a_tool_the_registry_does_not_know_never_runs_beside_a_peer() {
    assert!(!runs_beside_peers(&registry(), &call("c1", "read_file2")));
    assert!(!runs_beside_peers(&Registry::new(), &call("c1", "read_file")));
}

#[test]
fn a_call_the_provider_already_ran_has_nothing_left_to_run_beside() {
    let already_run = ToolCall::provider_executed(
        ToolCallId::new("r-provider").expect("a static call id"),
        tool("read_file"),
        "{}".to_owned(),
        "provider result".to_owned(),
    );

    assert!(!runs_beside_peers(&registry(), &already_run));
}

#[test]
fn the_classifier_keeps_one_leading_subagent_group() {
    let mut registry = Registry::new();
    for one in [
        Described::registered_with_kind("subagent", false, ToolActivityKind::Subagent),
        Described::registered("read_file", true),
    ] {
        registry.register(one).expect("distinct names");
    }
    let calls = [
        call("child_1", "subagent"),
        call("child_2", "subagent"),
        call("r-read", "read_file"),
    ];

    let group = leading_parallel_group(&registry, &calls);
    assert_eq!(group.kind, GroupKind::Subagent);
    assert_eq!(group.len, 2);
}

#[test]
fn every_declared_bounded_host_read_makes_one_bounded_group() {
    let mut registry = Registry::new();
    for one in [
        bounded_served_read("lookup_one", 2),
        bounded_served_read("lookup_two", 3),
        bounded_served_read("lookup_three", 2),
    ] {
        registry.register(one).expect("distinct names");
    }
    let calls = [
        call("first", "lookup_one"),
        call("second", "lookup_two"),
        call("third", "lookup_three"),
    ];

    let group = leading_parallel_group(&registry, &calls);

    assert_eq!(group.kind, GroupKind::BoundedRead);
    assert_eq!(group.len, 2);
}

#[test]
fn a_mixed_read_group_does_not_claim_the_bounded_host_policy() {
    let mut registry = Registry::new();
    for one in [
        bounded_served_read("lookup", 2),
        Described::registered("read_file", true),
    ] {
        registry.register(one).expect("distinct names");
    }
    let calls = [call("first", "lookup"), call("second", "read_file")];

    let group = leading_parallel_group(&registry, &calls);

    assert_eq!(group.kind, GroupKind::ReadOnly);
    assert_eq!(group.len, 2);
}

#[test]
fn a_bounded_host_read_of_capacity_one_is_not_a_run() {
    let mut registry = Registry::new();
    registry
        .register(bounded_served_read("lookup", 1))
        .expect("distinct names");
    let calls = [call("first", "lookup"), call("second", "lookup")];
    let asking = StepConditions {
        permission_mode: PermissionMode::Ask,
        ..conditions()
    };

    let group = leading_parallel_group(&registry, &calls);

    assert_eq!(group.kind, GroupKind::BoundedRead);
    assert_eq!(group.len, 1);
    assert_eq!(ParallelAdmission::of(asking, group.kind).run_length(group.len), 0);
}

#[test]
fn a_serial_host_read_stays_outside_a_parallel_group() {
    let mut registry = Registry::new();
    registry
        .register(served("lookup", HostToolEffect::ReadOnly))
        .expect("distinct names");
    let calls = [call("first", "lookup"), call("second", "lookup")];

    assert_eq!(leading_parallel_group(&registry, &calls), LeadingGroup::default());
}

#[test]
fn the_group_stops_at_the_first_call_that_could_change_something() {
    let calls = [
        call("r-read", "read_file"),
        call("grep_1", "grep_files"),
        call("r-write", "write_file"),
        call("s-read", "read_file"),
    ];

    assert_eq!(parallel_read_only_prefix_len(&registry(), &calls), 2);
}

#[test]
fn an_exclusive_read_fences_the_group_even_when_it_only_reads() {
    let calls = [
        call("read_1", "read_file"),
        call("exclusive_1", "exclusive_read"),
        call("read_2", "grep_files"),
    ];

    assert_eq!(parallel_read_only_prefix_len(&registry(), &calls), 1);
}

/// Which calls were observed, and whether the slow one had finished then.
#[derive(Default)]
struct Observed {
    order: Mutex<Vec<(usize, usize)>>,
}

struct WatchingFixture<'a> {
    fixture: &'a Fixture,
    finished: AtomicUsize,
}

#[async_trait(?Send)]
impl ParallelToolRunner for WatchingFixture<'_> {
    async fn execute(&self, call: &ToolCall, index: usize) -> Result<ToolExecutionResult, ToolRunError> {
        let result = self.fixture.execute(call, index).await;
        self.finished.fetch_add(1, Ordering::SeqCst);
        result
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        self.fixture.format_error(tool_name, error)
    }
}

struct ObservedWith<'a> {
    observed: &'a Observed,
    runner: &'a WatchingFixture<'a>,
}

impl ParallelAttemptObserver for ObservedWith<'_> {
    fn observe(&self, _call: &ToolCall, _attempt: &ParallelToolAttempt, index: usize) {
        let finished = self.runner.finished.load(Ordering::SeqCst);
        self.observed
            .order
            .lock()
            .expect("an uncontended lock")
            .push((index, finished));
    }
}

#[test]
fn the_completion_observer_runs_before_slower_siblings_finish_while_results_stay_ordered() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "slow output",
            yields: 50,
            ..Plan::default()
        },
        Plan {
            output: "fast output",
            ..Plan::default()
        },
    ]);
    let runner = WatchingFixture {
        fixture: &fixture,
        finished: AtomicUsize::new(0),
    };
    let observed = Observed::default();
    let observer = ObservedWith {
        observed: &observed,
        runner: &runner,
    };
    let calls = vec![call("slow", "read_file"), call("fast", "grep_files")];

    let run = block_on(run_parallel_read_only_calls(
        &calls,
        &runner,
        Some(&fixture.cancel),
        Some(&observer),
    ));

    assert_eq!(
        *observed.order.lock().expect("an uncontended lock"),
        vec![(1, 1), (0, 2)],
        "the fast call is observed while the slow one is still running"
    );
    let ids: Vec<&str> = run
        .attempts()
        .iter()
        .map(|attempt| attempt.completed().expect("ran").call_id.as_str())
        .collect();
    assert_eq!(ids, ["slow", "fast"]);
    assert_eq!(output(&run.attempts()[0]), "slow output");
    assert_eq!(output(&run.attempts()[1]), "fast output");
}

#[test]
fn every_call_is_observed_exactly_once_including_the_ones_a_stop_caught() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            cancels: true,
            ..Plan::default()
        },
        Plan {
            output: "second output",
            ..Plan::default()
        },
    ]);
    let runner = WatchingFixture {
        fixture: &fixture,
        finished: AtomicUsize::new(0),
    };
    let observed = Observed::default();
    let observer = ObservedWith {
        observed: &observed,
        runner: &runner,
    };
    let calls = vec![call("first", "read_file"), call("second", "grep_files")];

    let run = block_on(run_sequential_read_only_calls(
        &calls,
        &runner,
        Some(&fixture.cancel),
        Some(&observer),
    ));

    let indices: Vec<usize> = observed
        .order
        .lock()
        .expect("an uncontended lock")
        .iter()
        .map(|(index, _)| *index)
        .collect();
    assert_eq!(indices, [0, 1]);
    assert!(run.attempts()[1].is_cancelled());
    assert_eq!(run.first_cancelled_index(), Some(1));
}

#[test]
fn calls_run_together_and_come_back_in_the_order_they_were_asked_for() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            yields: 4,
            ..Plan::default()
        },
        Plan {
            error: Some(ToolRunError::Failed("TestExpectedEqual".to_owned())),
            yields: 2,
            ..Plan::default()
        },
        Plan {
            output: "third output",
            yields: 1,
            ..Plan::default()
        },
    ]);

    let run = block_on(run_parallel_read_only_calls(
        &reading_calls(),
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert_eq!(run.attempts().len(), 3);
    assert_eq!(output(&run.attempts()[0]), "first output");
    assert_eq!(output(&run.attempts()[2]), "third output");
    assert!(output(&run.attempts()[1]).contains("TestExpectedEqual"));
    assert!(run.first_cancelled_index().is_none());
    assert!(fixture.max_in_flight() > 1, "the group is not running together");
}

#[test]
fn a_bounded_group_overlaps_only_up_to_its_capacity_and_keeps_call_order() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            yields: 5,
            ..Plan::default()
        },
        Plan {
            output: "second output",
            yields: 3,
            ..Plan::default()
        },
        Plan {
            output: "third output",
            yields: 4,
            ..Plan::default()
        },
        Plan {
            output: "fourth output",
            yields: 1,
            ..Plan::default()
        },
    ]);
    let capacity = ToolConcurrencyCapacity::new(2).expect("a static capacity");
    let calls = [
        call("first", "read_file"),
        call("second", "grep_files"),
        call("third", "file_info"),
        call("fourth", "read_file"),
    ];

    let run = block_on(run_bounded_read_only_calls(
        &calls,
        &fixture,
        Some(&fixture.cancel),
        None,
        capacity,
    ));

    assert_eq!(fixture.max_in_flight(), 2);
    assert_eq!(
        run.attempts()
            .iter()
            .filter_map(|attempt| attempt.completed().map(|result| result.execution.model_output.as_str()))
            .collect::<Vec<_>>(),
        ["first output", "second output", "third output", "fourth output"],
    );
}

#[test]
fn a_stop_in_a_bounded_group_never_starts_calls_waiting_behind_the_capacity() {
    let fixture = Fixture::new(vec![
        Plan {
            answers_cancelled: true,
            cancels: true,
            yields: 2,
            ..Plan::default()
        },
        Plan {
            output: "second output",
            yields: 5,
            ..Plan::default()
        },
        Plan {
            output: "must not run",
            ..Plan::default()
        },
        Plan {
            output: "must not run",
            ..Plan::default()
        },
    ]);
    let capacity = ToolConcurrencyCapacity::new(2).expect("a static capacity");
    let calls = [
        call("first", "read_file"),
        call("second", "grep_files"),
        call("third", "file_info"),
        call("fourth", "file_info"),
    ];

    let run = block_on(run_bounded_read_only_calls(
        &calls,
        &fixture,
        Some(&fixture.cancel),
        None,
        capacity,
    ));

    assert_eq!(fixture.max_in_flight(), 2);
    assert_eq!(run.first_cancelled_index(), Some(0));
    assert!(matches!(
        run.attempts()[0],
        ParallelToolAttempt::Cancelled { dispatched: true }
    ));
    assert_eq!(output(&run.attempts()[1]), "second output");
    assert!(matches!(
        run.attempts()[2],
        ParallelToolAttempt::Cancelled { dispatched: false }
    ));
    assert!(matches!(
        run.attempts()[3],
        ParallelToolAttempt::Cancelled { dispatched: false }
    ));
}

#[test]
fn a_stop_names_the_call_it_caught_and_leaves_its_peers_alone() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            yields: 3,
            ..Plan::default()
        },
        Plan {
            error: Some(ToolRunError::Cancelled),
            yields: 1,
            cancels: true,
            ..Plan::default()
        },
        Plan {
            output: "third output",
            yields: 5,
            ..Plan::default()
        },
    ]);

    let run = block_on(run_parallel_read_only_calls(
        &reading_calls(),
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert_eq!(run.first_cancelled_index(), Some(1));
    assert_eq!(output(&run.attempts()[0]), "first output");
    // The call was running when the stop caught it, so it may have taken effect.
    assert!(matches!(
        run.attempts()[1],
        ParallelToolAttempt::Cancelled { dispatched: true }
    ));
    assert_eq!(output(&run.attempts()[2]), "third output");
    assert_eq!(fixture.in_flight.load(Ordering::SeqCst), 0);
}

#[test]
fn a_stop_is_recorded_by_whether_the_call_had_started() {
    let fixture = Fixture::new(vec![
        // Both start before the stop: the first asks for it, the second answers after it.
        Plan {
            answers_cancelled: true,
            cancels: true,
            yields: 1,
            ..Plan::default()
        },
        Plan {
            error: Some(ToolRunError::CancelledBeforeExecution),
            yields: 3,
            ..Plan::default()
        },
    ]);
    let calls = [call("first", "read_file"), call("second", "grep_files")];

    let run = block_on(run_parallel_read_only_calls(
        &calls,
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert_eq!(fixture.max_in_flight(), 2, "both calls started before the stop");
    // A call that answered as cancelled had started, so it may have taken effect.
    assert!(matches!(
        run.attempts()[0],
        ParallelToolAttempt::Cancelled { dispatched: true }
    ));
    // A runner that says the call never started is believed.
    assert!(matches!(
        run.attempts()[1],
        ParallelToolAttempt::Cancelled { dispatched: false }
    ));
}

#[test]
fn a_group_asked_to_stop_before_it_began_runs_nothing() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "must not run",
            ..Plan::default()
        },
        Plan {
            output: "must not run",
            ..Plan::default()
        },
    ]);
    fixture.cancel.cancel();
    let calls = [call("first", "read_file"), call("second", "grep_files")];

    let run = block_on(run_parallel_read_only_calls(
        &calls,
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert_eq!(run.first_cancelled_index(), Some(0));
    assert!(
        run.attempts()
            .iter()
            .all(|attempt| matches!(attempt, ParallelToolAttempt::Cancelled { dispatched: false }))
    );
    assert_eq!(fixture.max_in_flight(), 0);
}

#[test]
fn a_call_that_stopped_on_its_own_is_a_failure_rather_than_a_stopped_group() {
    let fixture = Fixture::new(vec![
        Plan {
            error: Some(ToolRunError::Cancelled),
            yields: 1,
            ..Plan::default()
        },
        Plan {
            output: "second output",
            yields: 4,
            cancels: true,
            ..Plan::default()
        },
        Plan {
            output: "third output",
            yields: 2,
            ..Plan::default()
        },
    ]);

    let run = block_on(run_parallel_read_only_calls(
        &reading_calls(),
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert!(fixture.cancel.is_cancelled());
    assert!(run.first_cancelled_index().is_none());
    assert!(output(&run.attempts()[0]).contains("Cancelled"));
    assert_eq!(output(&run.attempts()[1]), "second output");
    assert_eq!(output(&run.attempts()[2]), "third output");
}

#[test]
fn a_stop_that_arrives_after_every_call_finished_names_no_call_at_all() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            yields: 1,
            cancels: true,
            ..Plan::default()
        },
        Plan {
            output: "second output",
            yields: 3,
            ..Plan::default()
        },
    ]);
    let calls = [call("first", "read_file"), call("second", "grep_files")];

    let run = block_on(run_parallel_read_only_calls(
        &calls,
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert!(fixture.cancel.is_cancelled());
    assert!(run.first_cancelled_index().is_none());
    assert!(run.attempts().iter().all(|a| !a.is_cancelled()));
}

#[test]
fn a_read_that_came_back_having_changed_something_is_refused() {
    let fixture = Fixture::new(vec![Plan {
        output: "wrote something",
        side_effect: true,
        ..Plan::default()
    }]);
    let calls = [call("first", "read_file")];

    let run = block_on(run_parallel_read_only_calls(
        &calls,
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    let result = run.attempts()[0].completed().expect("a call that ran");
    assert_eq!(result.execution.model_output, UNSUPPORTED_SIDE_EFFECT);
    assert_eq!(result.execution.status, ToolExecutionStatus::Failure);
    assert!(!result.execution.finish_turn);
}

#[test]
fn a_group_run_one_at_a_time_stops_every_call_after_the_stop() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            cancels: true,
            ..Plan::default()
        },
        Plan {
            output: "must not run",
            ..Plan::default()
        },
        Plan {
            output: "must not run",
            ..Plan::default()
        },
    ]);

    let run = block_on(run_sequential_read_only_calls(
        &reading_calls(),
        &fixture,
        Some(&fixture.cancel),
        None,
    ));

    assert_eq!(output(&run.attempts()[0]), "first output");
    // Neither later call started, so neither can have taken effect.
    assert!(matches!(
        run.attempts()[1],
        ParallelToolAttempt::Cancelled { dispatched: false }
    ));
    assert!(matches!(
        run.attempts()[2],
        ParallelToolAttempt::Cancelled { dispatched: false }
    ));
    assert_eq!(run.first_cancelled_index(), Some(1));
    assert_eq!(fixture.max_in_flight(), 1);
}

#[test]
fn a_group_nobody_can_stop_runs_every_call() {
    let fixture = Fixture::new(vec![
        Plan {
            output: "first output",
            cancels: true,
            ..Plan::default()
        },
        Plan {
            output: "second output",
            ..Plan::default()
        },
    ]);
    let calls = [call("first", "read_file"), call("second", "grep_files")];

    let run = block_on(run_sequential_read_only_calls(&calls, &fixture, None, None));

    assert_eq!(output(&run.attempts()[1]), "second output");
    assert!(run.first_cancelled_index().is_none());
}

#[test]
fn what_a_nested_model_call_spent_is_reported_once_and_only_when_counted() {
    struct Counting(AtomicUsize);

    impl InnerToolUsageSink for Counting {
        fn record(&self, _tool_name: &ToolName, _usage: &ToolUsage) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let counting = Counting(AtomicUsize::new(0));
    let mut spent = ToolExecutionResult::success("done");
    spent.inner_usage = Some(ToolUsage::default());
    let free = ToolExecutionResult::success("done");

    report_inner_tool_usage(Some(&counting), &tool("read_file"), &free);
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);

    report_inner_tool_usage(Some(&counting), &tool("read_file"), &spent);
    assert_eq!(counting.0.load(Ordering::SeqCst), 1);

    report_inner_tool_usage(None, &tool("read_file"), &spent);
    assert_eq!(counting.0.load(Ordering::SeqCst), 1);
}

#[derive(Default)]
struct Recording {
    seen: Mutex<Vec<(String, bool, Option<ToolLifecycleId>)>>,
}

#[async_trait(?Send)]
impl ToolExecutor for Recording {
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.seen.lock().expect("a log no test poisoned").push((
            request.call.id.as_str().to_owned(),
            request.classification_complete,
            request.lifecycle_id,
        ));
        Ok(ToolExecutionResult::success(request.root_user_intent_context))
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        format!("{} could not run: {}", tool_name.as_str(), error.label())
    }
}

fn group<'turn>(
    executor: &'turn Recording,
    classification_complete: &'turn [bool],
    session_grants: &'turn SessionGrants,
) -> ParallelGroupRunner<'turn> {
    ParallelGroupRunner {
        executor,
        turn: TurnId::new(7),
        root_user_intent_context: "find the leak",
        current_turn_messages: &[],
        session_grants,
        advertised_dynamic_tool_names: &[],
        advertised_mcp_bindings: &[],
        max_tool_result_bytes: 4096,
        classification_complete,
        telemetry: None,
    }
}

#[test]
fn a_call_the_loop_has_already_classified_says_so_by_position() {
    let executor = Recording::default();
    let granted = SessionGrants::new();
    let runner = group(&executor, &[false, true], &granted);
    for (index, one) in [call("a", "read_file"), call("b", "grep_files")].iter().enumerate() {
        block_on(runner.execute(one, index)).expect("a runner that answers");
    }
    let seen = executor.seen.lock().expect("a log no test poisoned");
    assert!(!seen[0].1);
    assert!(seen[1].1);
}

#[test]
fn a_call_past_the_end_of_what_was_classified_was_not() {
    let executor = Recording::default();
    let granted = SessionGrants::new();
    let runner = group(&executor, &[true], &granted);
    block_on(runner.execute(&call("b", "grep_files"), 1)).expect("a runner that answers");
    let seen = executor.seen.lock().expect("a log no test poisoned");
    assert!(!seen[0].1);
}

#[test]
fn every_call_of_a_group_is_streamed_into_its_own_row_of_the_turn() {
    let executor = Recording::default();
    let granted = SessionGrants::new();
    let runner = group(&executor, &[], &granted);
    let one = call("a", "read_file");
    let result = block_on(runner.execute(&one, 0)).expect("a runner that answers");
    assert_eq!(result.model_output, "find the leak");
    let seen = executor.seen.lock().expect("a log no test poisoned");
    assert_eq!(seen[0].2, Some(ToolLifecycleId::new(TurnId::new(7), one.id.clone())));
}

#[test]
fn what_the_model_is_told_about_a_call_that_could_not_run_comes_from_the_executor() {
    let executor = Recording::default();
    let granted = SessionGrants::new();
    let runner = group(&executor, &[], &granted);
    assert_eq!(
        runner.format_error(&tool("read_file"), &ToolRunError::Cancelled),
        "read_file could not run: Cancelled"
    );
}

fn conditions() -> StepConditions {
    StepConditions {
        awaiting_vision: false,
        context_delta: false,
        permission_mode: PermissionMode::Auto,
        live_authority: false,
    }
}

#[test]
fn an_ordinary_step_may_run_its_read_only_calls_at_once() {
    assert_eq!(
        ParallelAdmission::of(conditions(), GroupKind::ReadOnly),
        ParallelAdmission::Admitted
    );
    assert_eq!(
        ParallelAdmission::of(
            StepConditions {
                permission_mode: PermissionMode::Yolo,
                ..conditions()
            },
            GroupKind::ReadOnly,
        ),
        ParallelAdmission::Admitted
    );
}

#[test]
fn a_step_that_stops_to_ask_runs_its_calls_one_at_a_time() {
    assert_eq!(
        ParallelAdmission::of(
            StepConditions {
                permission_mode: PermissionMode::Ask,
                ..conditions()
            },
            GroupKind::ReadOnly,
        ),
        ParallelAdmission::Refused
    );
}

#[test]
fn a_step_that_stops_to_ask_runs_only_declared_bounded_host_reads_together() {
    let asking = StepConditions {
        permission_mode: PermissionMode::Ask,
        ..conditions()
    };

    assert_eq!(
        ParallelAdmission::of(asking, GroupKind::BoundedRead),
        ParallelAdmission::Admitted
    );
    assert_eq!(
        ParallelAdmission::of(asking, GroupKind::ReadOnly),
        ParallelAdmission::Refused
    );
    assert_eq!(
        ParallelAdmission::of(asking, GroupKind::Subagent),
        ParallelAdmission::Admitted
    );
}

#[test]
fn bounded_host_reads_keep_every_independence_fence() {
    for conditions in [
        StepConditions {
            awaiting_vision: true,
            ..conditions()
        },
        StepConditions {
            context_delta: true,
            ..conditions()
        },
        StepConditions {
            live_authority: true,
            ..conditions()
        },
    ] {
        assert_eq!(
            ParallelAdmission::of(conditions, GroupKind::BoundedRead),
            ParallelAdmission::Refused
        );
    }
}

#[test]
fn a_step_that_stops_to_ask_still_runs_its_subagents_at_once() {
    for mode in [PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Yolo] {
        assert_eq!(
            ParallelAdmission::of(
                StepConditions {
                    permission_mode: mode,
                    ..conditions()
                },
                GroupKind::Subagent,
            ),
            ParallelAdmission::Admitted
        );
    }
    assert_eq!(
        ParallelAdmission::of(
            StepConditions {
                live_authority: true,
                ..conditions()
            },
            GroupKind::Subagent,
        ),
        ParallelAdmission::Refused
    );
    assert_eq!(
        ParallelAdmission::of(conditions(), GroupKind::None),
        ParallelAdmission::Refused
    );
}

#[test]
fn a_step_owing_a_look_at_an_image_runs_its_calls_one_at_a_time() {
    assert_eq!(
        ParallelAdmission::of(
            StepConditions {
                awaiting_vision: true,
                ..conditions()
            },
            GroupKind::ReadOnly,
        ),
        ParallelAdmission::Refused
    );
}

#[test]
fn a_step_showing_rules_the_model_has_not_read_runs_its_calls_one_at_a_time() {
    assert_eq!(
        ParallelAdmission::of(
            StepConditions {
                context_delta: true,
                ..conditions()
            },
            GroupKind::ReadOnly,
        ),
        ParallelAdmission::Refused
    );
}

#[test]
fn a_step_something_else_is_deciding_for_runs_its_calls_one_at_a_time() {
    assert_eq!(
        ParallelAdmission::of(
            StepConditions {
                live_authority: true,
                ..conditions()
            },
            GroupKind::ReadOnly,
        ),
        ParallelAdmission::Refused
    );
}

#[test]
fn a_run_of_one_call_is_not_worth_running_as_a_group() {
    assert_eq!(ParallelAdmission::Admitted.run_length(0), 0);
    assert_eq!(ParallelAdmission::Admitted.run_length(1), 0);
    assert_eq!(ParallelAdmission::Admitted.run_length(2), 2);
    assert_eq!(ParallelAdmission::Refused.run_length(5), 0);
}
