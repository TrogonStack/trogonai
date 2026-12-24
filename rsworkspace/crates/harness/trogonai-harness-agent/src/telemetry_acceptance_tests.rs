//! What a turn reports as spans, run through the real loop and dispatcher.

use super::*;

use std::sync::atomic::{AtomicU8, Ordering};

use trogonai_harness_contracts::provider::NetworkFailureCause;
use trogonai_harness_host::{Clock, Entropy};
use trogonai_harness_telemetry::{
    CapturingTelemetrySink, ModelCallFailure, ModelCallRecord, SpanContext, TelemetryRecord, ToolOutcome, TurnOutcome,
};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use super::loop_recovery_acceptance_tests::{
    RunControls, ScriptedRecovery, StoredTurn, fault, run_recording_with_controls, terminal,
};
use crate::turn_telemetry::{RemoteParent, SessionTelemetry, TurnTelemetry};

struct Counting(AtomicU8);

impl Entropy for Counting {
    fn fill(&self, bytes: &mut [u8]) {
        for byte in bytes {
            *byte = self.0.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        }
    }
}

fn session(rig: &Rig, sink: &Arc<CapturingTelemetrySink>) -> SessionTelemetry {
    let clock: Arc<dyn Clock> = Arc::new(rig.clock.clone());
    SessionTelemetry::new(sink.clone(), Arc::new(Counting(AtomicU8::new(0))), clock)
        .for_session(trogonai_harness_types::SessionId::new("telemetry").unwrap())
}

fn run(rig: &Rig, attempts: Vec<Vec<Result<StreamEvent, ProviderError>>>, telemetry: &TurnTelemetry) {
    run_under(rig, &a_config(), &a_named_job(), attempts, telemetry);
}

fn run_under(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    attempts: Vec<Vec<Result<StreamEvent, ProviderError>>>,
    telemetry: &TurnTelemetry,
) {
    let storage = StoredTurn::new(rig, config);
    let provider = ScriptedRecovery::with(attempts);
    run_recording_with_controls(
        rig,
        config,
        job,
        &provider,
        &storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: None,
            usage: None,
            telemetry: Some(telemetry),
        },
    )
    .unwrap();
}

fn tool_round(id: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    let call = ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("peek_file").unwrap(),
        "{}".into(),
    );
    vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![call],
        ..answering(None, FinishReason::ToolCalls)
    })))]
}

fn model_calls(records: &[TelemetryRecord]) -> Vec<&ModelCallRecord> {
    records
        .iter()
        .filter_map(|record| match record {
            TelemetryRecord::ModelCall(call) => Some(&**call),
            _ => None,
        })
        .collect()
}

fn kinds(records: &[TelemetryRecord]) -> Vec<&'static str> {
    records
        .iter()
        .map(|record| match record {
            TelemetryRecord::TurnStarted(_) => "turn_started",
            TelemetryRecord::TurnFinished(_) => "turn_finished",
            TelemetryRecord::ModelCall(_) => "model_call",
            TelemetryRecord::ToolCall(_) => "tool_call",
            TelemetryRecord::NetworkCall(_) => "network_call",
            TelemetryRecord::ContextRule(_) => "context_rule",
        })
        .collect()
}

#[test]
fn a_turn_reports_its_requests_and_its_tool_call_as_children_of_one_span() {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let turn = session(&rig, &sink).turn(NonZeroU64::MIN, None);

    run(&rig, vec![tool_round("call-1"), terminal("Read it.")], &turn);

    let records = sink.records();
    assert_eq!(
        kinds(&records),
        ["turn_started", "model_call", "tool_call", "model_call", "turn_finished"]
    );
    let root = turn.span();
    for record in &records[1..4] {
        let span = record.span().expect("a request or a call has a span");
        assert_eq!(span.context.trace_id, root.trace_id);
        assert_eq!(span.parent, Some(root.span_id));
        assert_ne!(span.context.span_id, root.span_id);
    }
    let TelemetryRecord::ToolCall(tool) = &records[2] else {
        unreachable!("the third record is the tool call");
    };
    assert_eq!(tool.call_id.as_str(), "call-1");
    assert_eq!(tool.tool.as_str(), "peek_file");
    let TelemetryRecord::TurnFinished(finished) = &records[4] else {
        unreachable!("the last record closes the turn");
    };
    assert_eq!(finished.outcome, TurnOutcome::Completed);
    assert_eq!(finished.span.context, root);
    assert!(records.iter().all(|record| {
        let scope = match record {
            TelemetryRecord::TurnStarted(r) => &r.scope,
            TelemetryRecord::TurnFinished(r) => &r.scope,
            TelemetryRecord::ModelCall(r) => &r.scope,
            TelemetryRecord::ToolCall(r) => &r.scope,
            TelemetryRecord::NetworkCall(r) => &r.scope,
            TelemetryRecord::ContextRule(r) => &r.scope,
        };
        scope.session.as_ref().map(|s| s.as_str()) == Some("telemetry")
    }));
    assert!(model_calls(&records).iter().all(|call| call.failure.is_none()));
    assert_eq!(tool.outcome, ToolOutcome::Succeeded);
    assert_eq!(tool.skill, None);
}

/// Answers every call as a `skill` call that loaded `code-review`.
struct LoadsSkill;

#[async_trait::async_trait(?Send)]
impl crate::runtime_deps::ToolExecutor for LoadsSkill {
    async fn execute(
        &self,
        _request: crate::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Result<crate::tool_contracts::ToolExecutionResult, crate::parallel_execution::ToolRunError> {
        Ok(crate::tool_contracts::ToolExecutionResult {
            skill: Some(trogonai_harness_types::skill_use::SkillUse::loaded("code-review")),
            ..crate::tool_contracts::ToolExecutionResult::success("<skill name=\"code-review\">")
        })
    }

    fn format_error(&self, _tool_name: &ToolName, error: &crate::parallel_execution::ToolRunError) -> String {
        error.label().to_owned()
    }
}

#[test]
fn a_turn_reports_the_definition_its_preamble_came_from_at_both_ends() {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let turn = session(&rig, &sink).turn(NonZeroU64::MIN, None);
    let definition = trogonai_harness_config::PromptPolicy::new("system").shared().digest();
    let mut config = a_config();
    config.preamble.definition = Some(definition);

    run_under(&rig, &config, &a_named_job(), vec![terminal("Done.")], &turn);

    let version = Some(format!("sha256:{definition}"));
    let records = sink.records();
    let Some(TelemetryRecord::TurnStarted(started)) = records.first() else {
        unreachable!("the first record opens the turn");
    };
    let Some(TelemetryRecord::TurnFinished(finished)) = records.last() else {
        unreachable!("the last record closes the turn");
    };
    assert_eq!(started.agent_version, version);
    assert_eq!(finished.agent_version, version);
}

/// The model profile a run of `job` reports at the opening and the ending of its turn.
fn reported_profiles(job: &QueuedPrompt) -> (Option<String>, Option<String>) {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let turn = session(&rig, &sink).turn(NonZeroU64::MIN, None);

    run_under(&rig, &a_config(), job, vec![terminal("Done.")], &turn);

    let records = sink.records();
    let Some(TelemetryRecord::TurnStarted(started)) = records.first() else {
        unreachable!("the first record opens the turn");
    };
    let Some(TelemetryRecord::TurnFinished(finished)) = records.last() else {
        unreachable!("the last record closes the turn");
    };
    (started.model_profile.clone(), finished.model_profile.clone())
}

#[test]
fn a_turn_on_an_anthropic_model_reports_the_anthropic_family_profile() {
    let profile = Some("family/anthropic".to_owned());

    assert_eq!(reported_profiles(&a_named_job()), (profile.clone(), profile));
}

#[test]
fn a_turn_on_a_model_with_its_own_profile_reports_that_profile() {
    let mut job = a_named_job();
    job.route.model = ModelId::new("zai/glm-5.2").expect("a well-formed model id");
    let profile = Some("model/zai/glm-5.2".to_owned());

    assert_eq!(reported_profiles(&job), (profile.clone(), profile));
}

#[test]
fn a_turn_on_a_slug_that_names_no_vendor_reports_its_routes_family() {
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Codex;
    job.route.model = ModelId::new("gpt-5.5").expect("a well-formed model id");
    let profile = Some("family/openai".to_owned());

    assert_eq!(reported_profiles(&job), (profile.clone(), profile));
}

#[test]
fn a_call_that_loaded_a_skill_reports_the_skill_it_loaded() {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let turn = session(&rig, &sink).turn(NonZeroU64::MIN, None);
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let call = ToolCall::local(
        ToolCallId::new("call-skill").unwrap(),
        ToolName::new("skill").unwrap(),
        r#"{"name":"code-review"}"#.into(),
    );
    let provider = ScriptedRecovery::with(vec![
        vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![call],
            ..answering(None, FinishReason::ToolCalls)
        })))],
        terminal("Reviewed."),
    ]);

    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
        let tools = ToolDispatchSeams {
            executor: &LoadsSkill,
            surfaces: crate::step_dispatch::SerialCallSurfaces {
                text: tools.surfaces.text,
                diffs: tools.surfaces.diffs,
                commands: tools.surfaces.commands,
                interactive: tools.surfaces.interactive,
                feedback: tools.surfaces.feedback,
                committed: tools.surfaces.committed,
                deferred: tools.surfaces.deferred,
                language: tools.surfaces.language,
            },
            ..*tools
        };
        run_recording_with_controls(
            &rig,
            &config,
            &a_named_job(),
            &provider,
            &storage,
            Some(&tools),
            RunControls {
                surface: &rig.surface,
                parent: None,
                usage: None,
                telemetry: Some(&turn),
            },
        )
        .unwrap();
    });

    let records = sink.records();
    let tool = records
        .iter()
        .find_map(|record| match record {
            TelemetryRecord::ToolCall(call) => Some(call),
            _ => None,
        })
        .expect("the skill call is reported");
    assert_eq!(tool.tool.as_str(), "skill");
    assert_eq!(
        tool.skill,
        Some(trogonai_harness_types::skill_use::SkillUse::loaded("code-review"))
    );
}

#[test]
fn a_retried_request_is_reported_once_for_each_attempt_it_spent() {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let turn = session(&rig, &sink).turn(NonZeroU64::MIN, None);

    run(
        &rig,
        vec![
            fault(NetworkFailureCause::ConnectivityLost, None),
            terminal("Answer after the outage."),
        ],
        &turn,
    );

    let records = sink.records();
    let calls = model_calls(&records);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].attempt, 1);
    assert_eq!(calls[0].failure, Some(ModelCallFailure::Transport));
    assert_eq!(calls[0].finish_reason, None);
    assert_eq!(calls[1].attempt, 2);
    assert_eq!(calls[1].failure, None);
    assert_eq!(calls[1].finish_reason.as_deref(), Some("stop"));
    assert!(calls[1].first_output_at.is_some());
}

#[test]
fn a_turn_continues_the_trace_its_caller_started() {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let caller = SpanContext::from_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").unwrap();
    let turn = session(&rig, &sink).turn(
        NonZeroU64::MIN,
        Some(RemoteParent {
            context: caller,
            trace_state: None,
        }),
    );

    run(&rig, vec![terminal("Joined.")], &turn);

    let records = sink.records();
    let TelemetryRecord::TurnStarted(started) = &records[0] else {
        unreachable!("the first record opens the turn");
    };
    assert_eq!(started.span.context.trace_id, caller.trace_id);
    assert_eq!(started.span.parent, Some(caller.span_id));
    assert_eq!(started.previous_turn, None);
    let calls = model_calls(&records);
    assert_eq!(calls[0].span.context.trace_id, caller.trace_id);
}

#[test]
fn the_next_turn_of_a_session_starts_its_own_trace_linked_to_the_last() {
    let rig = Rig::new();
    let sink = Arc::new(CapturingTelemetrySink::new());
    let session = session(&rig, &sink);
    let first = session.turn(NonZeroU64::MIN, None);
    run(&rig, vec![terminal("One.")], &first);
    let _ = sink.drain();

    let second = session.turn(NonZeroU64::new(2).unwrap(), None);
    run(&rig, vec![terminal("Two.")], &second);

    let records = sink.records();
    let TelemetryRecord::TurnStarted(started) = &records[0] else {
        unreachable!("the first record opens the turn");
    };
    assert_ne!(started.span.context.trace_id, first.span().trace_id);
    assert_eq!(started.previous_turn, Some(first.span()));
}
