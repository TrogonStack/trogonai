use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_types::{EffortName, ModelId, ToolCallId, ToolName};

use super::*;

fn traced(scopes: &str) -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(scopes)))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a valid tool name")
}

fn model(name: &str) -> ModelId {
    ModelId::new(name).expect("a valid model id")
}

fn call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a non-empty call id"),
        ToolName::new(name).expect("a valid tool name"),
        arguments_json.to_owned(),
    )
}

fn step_context() -> TraceContext {
    TraceContext::new()
        .with_turn(NonZeroU64::new(7).expect("a turn"))
        .with_step(NonZeroU64::new(3).expect("a step"))
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn accumulator(prompt: &str) -> TurnSummaryAccumulator {
    TurnSummaryAccumulator::new(at(0), prompt)
}

#[test]
fn a_turn_that_submitted_nothing_knows_its_input_exactly() {
    assert_eq!(accumulator("").token_progress().input, TokenCount::Exact(0));
}

#[test]
fn a_turn_that_submitted_a_prompt_only_estimates_it() {
    let input = accumulator("count these words please").token_progress().input;
    assert!(!input.is_exact());
    assert!(input.value() > 0);
}

#[test]
fn text_arriving_with_no_request_in_flight_is_reported_as_such() {
    let mut turn = accumulator("");
    assert_eq!(
        turn.consume_content("hello"),
        TokenProgressUpdate::Invalid,
        "there is nothing for the text to belong to"
    );
    assert_eq!(turn.consume_reasoning("hmm"), TokenProgressUpdate::Invalid);
    assert_eq!(turn.consume_tool_input("{"), TokenProgressUpdate::Invalid);
}

#[test]
fn text_that_does_not_move_the_estimate_asks_for_no_redraw() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    assert_eq!(turn.consume_content("hello"), TokenProgressUpdate::Changed);
    assert_eq!(
        turn.consume_content(""),
        TokenProgressUpdate::Unchanged,
        "nothing arrived, so nothing changed"
    );
}

#[test]
fn tool_arguments_count_the_same_way_response_text_does() {
    let mut spoken = accumulator("");
    spoken.prepare_token_request();
    spoken.consume_content("alpha beta gamma delta");

    let mut called = accumulator("");
    called.prepare_token_request();
    called.consume_tool_input("alpha beta gamma delta");

    assert_eq!(
        called.token_progress().output.value(),
        spoken.token_progress().output.value(),
        "a turn composing one large tool call is still spending output tokens"
    );
    assert!(called.token_progress().output.value() > 0);
}

#[test]
fn all_three_streams_are_billed_together() {
    fn alone(stream: fn(&mut TurnSummaryAccumulator, &str) -> TokenProgressUpdate) -> u64 {
        let mut turn = accumulator("");
        turn.prepare_token_request();
        stream(&mut turn, "some words to count");
        turn.token_progress().output.value()
    }

    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.consume_content("some words to count");
    turn.consume_reasoning("some words to count");
    turn.consume_tool_input("some words to count");

    let each = alone(TurnSummaryAccumulator::consume_content);
    assert!(each > 0);
    assert_eq!(turn.token_progress().output.value(), each * 3);
    assert_eq!(each, alone(TurnSummaryAccumulator::consume_reasoning));
    assert_eq!(each, alone(TurnSummaryAccumulator::consume_tool_input));
}

#[test]
fn a_count_still_being_counted_is_never_exact() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.consume_content("still writing");
    assert!(
        !turn.token_progress().output.is_exact(),
        "the request has not settled, so the number is not one the provider vouched for"
    );
}

#[test]
fn a_provider_that_reported_usage_settles_the_count() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.consume_content("a b c d e f");
    let update = turn.reconcile_token_request(
        ProviderUsage {
            input_tokens: None,
            output_tokens: Some(41),
            ..ProviderUsage::default()
        },
        false,
    );
    assert_eq!(update, TokenProgressUpdate::Changed);
    assert_eq!(turn.token_progress().output, TokenCount::Exact(41));
}

#[test]
fn a_delivery_trogonai_is_unsure_of_leaves_the_count_an_estimate() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.reconcile_token_request(
        ProviderUsage {
            input_tokens: None,
            output_tokens: Some(41),
            ..ProviderUsage::default()
        },
        true,
    );
    let output = turn.token_progress().output;
    assert_eq!(output.value(), 41, "the number the provider gave is kept");
    assert!(!output.is_exact(), "it may be about a response the turn never received");
}

#[test]
fn a_provider_that_reported_nothing_leaves_the_estimate_standing() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.consume_content("a b c");
    let estimated = turn.token_progress().output.value();
    turn.reconcile_token_request(ProviderUsage::default(), false);
    assert_eq!(turn.token_progress().output, TokenCount::Estimated(estimated));
}

#[test]
fn settling_a_request_nobody_opened_is_reported_as_invalid() {
    let mut turn = accumulator("");
    assert_eq!(
        turn.reconcile_token_request(ProviderUsage::default(), false),
        TokenProgressUpdate::Invalid
    );
}

#[test]
fn a_call_that_never_left_is_billed_for_nothing() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.finish_token_request_without_usage(false);
    assert_eq!(
        turn.token_progress().output,
        TokenCount::Exact(0),
        "nothing was sent, so the turn still knows its output exactly"
    );
}

#[test]
fn a_call_that_may_have_left_is_billed_for_what_it_estimated() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.finish_token_request_without_usage(true);
    assert!(
        !turn.token_progress().output.is_exact(),
        "trogonai-agent cannot say the call was free when it cannot say the call was never made"
    );
}

#[test]
fn a_call_that_produced_output_before_dying_is_billed_for_it() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.consume_content("a b c");
    let showing = turn.token_progress().output;
    assert_eq!(
        turn.finish_token_request_without_usage(false),
        TokenProgressUpdate::Unchanged,
        "the estimate was already on screen, so settling it moves nothing"
    );
    assert_eq!(
        turn.token_progress().output,
        showing,
        "what the turn was showing is what it keeps"
    );
    assert_eq!(showing, TokenCount::Estimated(3));
}

#[test]
fn closing_a_request_nobody_opened_changes_nothing() {
    let mut turn = accumulator("");
    assert_eq!(
        turn.finish_token_request_without_usage(true),
        TokenProgressUpdate::Unchanged
    );
}

#[test]
fn one_exact_step_and_one_estimated_step_make_an_estimated_turn() {
    let mut turn = accumulator("");
    turn.prepare_token_request();
    turn.reconcile_token_request(
        ProviderUsage {
            input_tokens: None,
            output_tokens: Some(10),
            ..ProviderUsage::default()
        },
        false,
    );
    assert_eq!(turn.token_progress().output, TokenCount::Exact(10));

    turn.prepare_token_request();
    turn.consume_content("a b c");
    turn.finish_token_request_without_usage(false);

    let output = turn.token_progress().output;
    assert_eq!(output.value(), 13, "both steps are billed to the turn");
    assert!(
        !output.is_exact(),
        "one step nobody vouched for makes the turn's total an estimate"
    );
}

#[test]
fn every_wait_the_turn_sat_through_is_added_up() {
    let mut turn = accumulator("");
    turn.add_thinking_wait(at(1), at(4));
    turn.add_thinking_wait(at(10), at(12));
    let summary = turn.finish(&FixedClock::new());
    assert_eq!(summary.thinking, Duration::from_secs(5));
}

#[test]
fn a_wait_that_ended_before_it_began_is_not_a_wait() {
    let mut turn = accumulator("");
    turn.add_thinking_wait(at(9), at(4));
    turn.add_thinking_wait(at(4), at(4));
    assert_eq!(turn.finish(&FixedClock::new()).thinking, Duration::ZERO);
}

#[test]
fn a_turn_is_as_long_as_the_clock_says_it_is() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(30));
    let turn = TurnSummaryAccumulator::new(at(10), "");
    assert_eq!(turn.finish(&clock).duration, Duration::from_secs(20));
}

#[test]
fn a_clock_that_went_backwards_reports_no_time_at_all() {
    let turn = TurnSummaryAccumulator::new(at(30), "");
    assert_eq!(turn.finish(&FixedClock::new()).duration, Duration::ZERO);
}

#[test]
fn a_gateway_call_is_timed_against_the_clock_that_finished_it() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(750));
    let traced = gateway_call_metric(
        &clock,
        GatewayCall {
            model: "anthropic/claude-opus-5",
            started_at: SystemTime::UNIX_EPOCH,
            status: HttpStatus::new(200),
            response_bytes: 4_096,
            tokens: TurnTokens::default(),
            origin: CallOrigin::default(),
            purpose: ModelPurpose::Agent,
            failure: None,
            stop_reason: Some("stop"),
            diagnostics: GatewayFailureDiagnostics::default(),
        },
    );
    assert_eq!(traced.duration(), Duration::from_millis(750));
    assert_eq!(traced.status(), Some(HttpStatus::new(200)));
    assert_eq!(traced.kind(), NetworkCallKind::Gateway);
}

#[test]
fn a_gateway_call_that_said_nothing_about_its_shape_is_not_diagnosed() {
    let traced = gateway_call_metric(
        &FixedClock::new(),
        GatewayCall {
            model: "anthropic/claude-opus-5",
            started_at: SystemTime::UNIX_EPOCH,
            status: HttpStatus::new(200),
            response_bytes: 0,
            tokens: TurnTokens::default(),
            origin: CallOrigin::default(),
            purpose: ModelPurpose::Agent,
            failure: None,
            stop_reason: None,
            diagnostics: GatewayFailureDiagnostics::default(),
        },
    );
    assert!(traced.diagnostics().is_none());
}

#[test]
fn a_refused_request_keeps_what_the_gateway_complained_about() {
    let traced = gateway_call_metric(
        &FixedClock::new(),
        GatewayCall {
            model: "anthropic/claude-opus-5",
            started_at: SystemTime::UNIX_EPOCH,
            status: HttpStatus::new(400),
            response_bytes: 128,
            tokens: TurnTokens::default(),
            origin: CallOrigin::default(),
            purpose: ModelPurpose::Agent,
            failure: Some("invalid_request_error"),
            stop_reason: None,
            diagnostics: GatewayFailureDiagnostics {
                schema: Some("tools.0.input_schema: expected object"),
                request_shape: Some("messages=3 tools=7"),
            },
        },
    );
    let diagnostics = traced.diagnostics().expect("the gateway said something");
    assert_eq!(
        diagnostics.schema.as_ref().map(|schema| schema.text()),
        Some("tools.0.input_schema: expected object")
    );
    assert_eq!(diagnostics.request_shape.text(), "messages=3 tools=7");
}

#[test]
fn nothing_to_list_says_so_rather_than_leaving_the_field_blank() {
    assert_eq!(completed_tool_names_compact(&[]), "none");
    assert_eq!(history_turn_kinds(&[]), "none");
    assert_eq!(message_roles(&[]), "none");
}

#[test]
fn a_list_of_names_is_joined_by_commas() {
    let names = vec![tool("read_file"), tool("write_file")];
    assert_eq!(completed_tool_names_compact(&names), "read_file,write_file");
}

#[test]
fn the_roles_are_traced_in_the_order_they_are_sent() {
    let messages = vec![
        Message::system("be helpful"),
        Message::user("go"),
        Message::assistant(Some("on it".to_owned()), Vec::new()),
    ];
    assert_eq!(message_roles(&messages), "system,user,assistant");
}

#[test]
fn permission_feedback_is_traced_as_the_role_it_is_sent_under() {
    let messages = vec![Message::permission_feedback("allow it")];
    assert_eq!(
        message_roles(&messages),
        "user",
        "the distinction is trogonai's, and a provider has no field for it"
    );
}

#[test]
fn a_route_that_answered_badly_says_what_it_answered_and_what_is_next() {
    let (tracer, sink) = traced("agent");
    let route = RecoveryRoute::new(model("fast-model"), true, true);
    let completion = ProviderCompletion {
        finish_reason: Some(trogonai_harness_types::FinishReason::ProviderError),
        provider_failure_detail: Some("upstream said no".to_owned()),
        ..ProviderCompletion::default()
    };

    trace_route_failure(
        &tracer,
        RouteFailureTrace {
            context: step_context(),
            selected_model: "chosen-model",
            route: &route,
            attempt: Attempt::new(2, 5),
            completion: &completion,
            progress: StreamProgress {
                text_bytes: 12,
                attempt_text_bytes: 12,
                saw_tool_start: true,
                saw_provider_tool_start: false,
            },
            next: RouteFailureNext::Retrying,
        },
    );

    let written = sink.written();
    assert!(written.contains("event=route_failure turn_id=7 step_id=3"), "{written}");
    assert!(
        written.contains("selected_model=chosen-model route=fast-model fast_mode=true semantic_attempt=2/5"),
        "{written}"
    );
    assert!(
        written.contains("http_status=200 finish_reason=error saw_content=true"),
        "{written}"
    );
    assert!(
        written.contains("saw_tool_start=true retry=true detail=upstream said no"),
        "{written}"
    );
}

#[test]
fn a_route_failure_that_showed_nothing_says_so() {
    let (tracer, sink) = traced("agent");
    let route = RecoveryRoute::new(model("chosen-model"), false, false);
    let completion = ProviderCompletion {
        finish_reason: Some(trogonai_harness_types::FinishReason::ContentFilter),
        ..ProviderCompletion::default()
    };

    trace_route_failure(
        &tracer,
        RouteFailureTrace {
            context: step_context(),
            selected_model: "chosen-model",
            route: &route,
            attempt: Attempt::new(5, 5),
            completion: &completion,
            progress: StreamProgress::default(),
            next: RouteFailureNext::GivingUp,
        },
    );

    let written = sink.written();
    assert!(
        written.contains("finish_reason=content-filter saw_content=false"),
        "{written}"
    );
    assert!(
        written.contains("saw_tool_start=false retry=false detail="),
        "{written}"
    );
}

#[test]
fn a_completion_that_never_said_why_it_stopped_is_not_a_route_failure() {
    let (tracer, sink) = traced("agent");
    let route = RecoveryRoute::new(model("chosen-model"), false, false);

    trace_route_failure(
        &tracer,
        RouteFailureTrace {
            context: step_context(),
            selected_model: "chosen-model",
            route: &route,
            attempt: Attempt::new(1, 5),
            completion: &ProviderCompletion::default(),
            progress: StreamProgress::default(),
            next: RouteFailureNext::Retrying,
        },
    );

    assert!(sink.written().is_empty(), "{}", sink.written());
}

#[test]
fn a_turn_that_ran_out_of_steps_says_which_step_it_stopped_on() {
    let (tracer, sink) = traced("agent");
    let last = call("call-9", "read_file", "{}");

    trace_step_limit_reached(
        &tracer,
        StepLimitTrace {
            context: step_context(),
            step_index: 12,
            step_limit: 12,
            gateway_message_count: 40,
            completed_tool_names: &[tool("read_file"), tool("write_file")],
            last_tool_call: Some(&last),
        },
    );

    let written = sink.written();
    assert!(
        written.contains("event=step_limit_reached turn_id=7 step_id=3"),
        "{written}"
    );
    assert!(
        written.contains("step_index=12 step_limit=12 gateway_messages=40"),
        "{written}"
    );
    assert!(
        written.contains("completed_tool_count=2 completed_tool_names=read_file,write_file"),
        "{written}"
    );
    assert!(
        written.contains("last_tool_call_name=read_file last_tool_call_id=call-9"),
        "{written}"
    );
}

#[test]
fn a_turn_that_never_called_a_tool_names_none_rather_than_nothing() {
    let (tracer, sink) = traced("agent");

    trace_step_limit_reached(
        &tracer,
        StepLimitTrace {
            context: step_context(),
            step_index: 1,
            step_limit: 1,
            gateway_message_count: 2,
            completed_tool_names: &[],
            last_tool_call: None,
        },
    );

    let written = sink.written();
    assert!(
        written.contains("completed_tool_count=0 completed_tool_names=none"),
        "{written}"
    );
    assert!(
        written.contains("last_tool_call_name=none last_tool_call_id=none"),
        "{written}"
    );
}

#[test]
fn a_trace_nobody_asked_for_costs_nothing_to_not_write() {
    let (tracer, sink) = traced("gateway");

    trace_step_limit_reached(
        &tracer,
        StepLimitTrace {
            context: step_context(),
            step_index: 1,
            step_limit: 1,
            gateway_message_count: 2,
            completed_tool_names: &[],
            last_tool_call: None,
        },
    );

    assert!(sink.lines().is_empty());
}

#[test]
fn every_call_the_model_asked_for_is_written_down_with_its_arguments() {
    let (tracer, sink) = traced("tool");
    let calls = [
        call("a", "read_file", r#"{"path":"/w/main.rs"}"#),
        call("b", "list_files", "{}"),
    ];

    trace_returned_tool_calls(&tracer, step_context(), &calls);

    let lines = sink.lines();
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].contains("call_id=a tool_name=read_file args_bytes=21"),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains("args_preview="), "{}", lines[0]);
    assert!(lines[1].contains("call_id=b tool_name=list_files"), "{}", lines[1]);
}

#[test]
fn arguments_a_model_wrote_reach_the_log_as_a_preview_and_not_as_themselves() {
    let (tracer, sink) = traced("tool");
    let calls = [call("a", "run", r#"{"secret":"hunter2"}"#)];

    trace_returned_tool_calls(&tracer, step_context(), &calls);

    let written = sink.written();
    assert!(!written.contains("secret"), "a preview drops the keys: {written}");
    assert!(written.contains("args_bytes=20"), "{written}");
}

#[test]
fn a_cancelled_turn_says_whether_it_knew_what_was_running() {
    let (tracer, sink) = traced("interrupt");

    trace_cancel_observed(&tracer, step_context(), true);
    trace_cancel_observed(&tracer, step_context(), false);

    let lines = sink.lines();
    assert!(lines[0].contains("event=cancel_observed"), "{}", lines[0]);
    assert!(lines[0].contains("active_tool_known=true"), "{}", lines[0]);
    assert!(lines[1].contains("active_tool_known=false"), "{}", lines[1]);
}

#[test]
fn an_option_the_model_took_is_reported_as_selected() {
    let (tracer, sink) = traced("gateway");
    let options = ProviderOptions {
        reasoning: Some(EffortName::new("high").expect("a level")),
        fast: true,
        ..ProviderOptions::default()
    };

    trace_gateway_provider_options(
        &tracer,
        step_context(),
        "zai/glm-5.2",
        true,
        &ReasoningEffort::Named(EffortName::new("high").expect("a level")),
        &options,
    );

    let written = sink.written();
    assert!(
        written.contains("model=zai/glm-5.2 fast_mode=true effort=high"),
        "{written}"
    );
    assert!(written.contains("reasoning=selected fast=selected"), "{written}");
}

#[test]
fn an_option_nobody_asked_for_is_not_reported_as_one_the_model_refused() {
    let (tracer, sink) = traced("gateway");

    trace_gateway_provider_options(
        &tracer,
        step_context(),
        "zai/glm-5.2",
        false,
        &ReasoningEffort::Auto,
        &ProviderOptions::default(),
    );

    let written = sink.written();
    assert!(written.contains("reasoning=default fast=default"), "{written}");
}

#[test]
fn an_option_a_person_asked_for_and_did_not_get_is_the_line_worth_reading() {
    let (tracer, sink) = traced("gateway");

    trace_gateway_provider_options(
        &tracer,
        step_context(),
        "zai/glm-5.2",
        true,
        &ReasoningEffort::Named(EffortName::new("high").expect("a level")),
        &ProviderOptions::default(),
    );

    let written = sink.written();
    assert!(
        written.contains("reasoning=unsupported_or_missing fast=unsupported_or_missing"),
        "{written}"
    );
}
