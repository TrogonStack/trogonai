use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Metric, metric, number_data_point};
use opentelemetry_proto::tonic::trace::v1::{Span as ProtoSpan, span, status};
use prost::Message;

use super::*;
use crate::model::{
    ContextRule, ModelCall, ModelCallFailure, ModelPurpose, NetworkCall, NetworkCallKind, Scope, SpanContext,
    SpanPosition, TokenUsage, ToolCall, ToolKind, ToolOutcome, TurnFinished, TurnOutcome,
};

const SECOND: u64 = 1_000_000_000;
const VERSION: &str = "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
/// The profile an Anthropic model's turn runs under.
const PROFILE: &str = "family/anthropic";

fn config() -> Config {
    Config {
        traces_endpoint: Some(Endpoint::parse("https://collector.example/v1/traces").unwrap()),
        metrics_endpoint: Some(Endpoint::parse("https://collector.example/v1/metrics").unwrap()),
        logs_endpoint: Some(Endpoint::parse("https://collector.example/v1/logs").unwrap()),
        headers: Vec::new(),
        timeout_millis: 10_000,
        resource: vec![
            ("service.name".to_owned(), "agent-under-test".to_owned()),
            ("service.instance.id".to_owned(), "instance-1".to_owned()),
        ],
        agent_name: "trogonai".to_owned(),
    }
}

fn context(span: u8) -> SpanContext {
    SpanContext {
        trace_id: [7; 16],
        span_id: [span; 8],
        flags: 0x03,
    }
}

fn root() -> SpanPosition {
    SpanPosition {
        context: context(1),
        parent: None,
    }
}

fn child(span: u8) -> SpanPosition {
    SpanPosition {
        context: context(span),
        parent: Some([1; 8]),
    }
}

fn scope() -> Scope {
    Scope {
        session: Some("session-1".to_owned()),
        turn: Some(1),
        step: Some(4),
        subagent: None,
    }
}

fn started() -> Record {
    Record::TurnStarted(TurnStarted {
        span: root(),
        scope: scope(),
        started_at: 100 * SECOND,
        trace_state: Some("vendor=opaque".to_owned()),
        previous_turn: Some(SpanContext {
            trace_id: [9; 16],
            span_id: [9; 8],
            flags: 0x01,
        }),
        agent_version: Some(VERSION.to_owned()),
        model_profile: Some(PROFILE.to_owned()),
    })
}

fn finished(outcome: TurnOutcome) -> Record {
    Record::TurnFinished(TurnFinished {
        span: root(),
        scope: scope(),
        started_at: 100 * SECOND,
        duration: 12 * SECOND,
        outcome,
        agent_version: Some(VERSION.to_owned()),
        model_profile: Some(PROFILE.to_owned()),
    })
}

fn model_call(span: u8, usage: Option<TokenUsage>, failure: Option<ModelCallFailure>) -> Record {
    Record::ModelCall(ModelCall {
        span: child(span),
        scope: scope(),
        started_at: 101 * SECOND,
        duration: SECOND / 2,
        first_output_at: Some(101 * SECOND + SECOND / 10),
        purpose: ModelPurpose::Agent,
        attempt: 1,
        provider: Some("anthropic".to_owned()),
        requested_model: "a-model".to_owned(),
        response_model: None,
        response_id: Some("gen_1".to_owned()),
        usage,
        finish_reason: failure.is_none().then(|| "stop".to_owned()),
        failure,
    })
}

fn tool_call(span: u8, outcome: ToolOutcome) -> Record {
    Record::ToolCall(ToolCall {
        span: child(span),
        scope: scope(),
        started_at: 102 * SECOND,
        duration: SECOND / 20,
        tool: "read_file".to_owned(),
        call_id: "call-1".to_owned(),
        kind: ToolKind::Builtin,
        outcome,
        skill: None,
    })
}

/// A `skill` call that loaded `code-review`, or read `resource` of it.
fn skill_call(span: u8, resource: Option<&str>) -> Record {
    let Record::ToolCall(call) = tool_call(span, ToolOutcome::Succeeded) else {
        unreachable!("a tool call");
    };
    Record::ToolCall(ToolCall {
        tool: "skill".to_owned(),
        skill: Some(crate::model::SkillUse {
            name: "code-review".to_owned(),
            resource: resource.map(str::to_owned),
        }),
        ..call
    })
}

fn usage(input: u64, output: u64) -> TokenUsage {
    TokenUsage {
        input: Some(input),
        output: Some(output),
        cache_read: Some(input / 2),
        cache_write: None,
        reasoning: None,
        charged_micros: Some(1_500),
    }
}

fn spans_of(outgoing: &Outgoing) -> Vec<ProtoSpan> {
    outgoing
        .traces
        .iter()
        .flat_map(|(body, _)| {
            ExportTraceServiceRequest::decode(body.as_slice())
                .expect("a trace request the upstream messages read")
                .resource_spans
        })
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .collect()
}

fn metrics_of(outgoing: &Outgoing) -> Vec<Metric> {
    let (body, _) = outgoing.metrics.as_ref().expect("metrics were sent");
    ExportMetricsServiceRequest::decode(body.as_slice())
        .expect("a metrics request the upstream messages read")
        .resource_metrics
        .into_iter()
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .collect()
}

fn attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a any_value::Value> {
    attributes
        .iter()
        .find(|pair| pair.key == key)
        .and_then(|pair| pair.value.as_ref())
        .and_then(|value: &AnyValue| value.value.as_ref())
}

fn string(attributes: &[KeyValue], key: &str) -> Option<String> {
    match attribute(attributes, key) {
        Some(any_value::Value::StringValue(text)) => Some(text.clone()),
        _ => None,
    }
}

fn named<'a>(metrics: &'a [Metric], name: &str) -> &'a Metric {
    metrics
        .iter()
        .find(|metric| metric.name == name)
        .unwrap_or_else(|| panic!("no metric {name}"))
}

fn counter_total(metric: &Metric) -> i64 {
    let Some(metric::Data::Sum(sum)) = &metric.data else {
        panic!("{} is not a sum", metric.name);
    };
    assert!(sum.is_monotonic);
    assert_eq!(sum.aggregation_temporality, AggregationTemporality::Cumulative as i32);
    sum.data_points
        .iter()
        .map(|point| match point.value {
            Some(number_data_point::Value::AsInt(value)) => value,
            other => panic!("not an integer point: {other:?}"),
        })
        .sum()
}

#[test]
fn a_turn_becomes_one_trace_of_a_root_a_request_and_a_tool_call() {
    let mut exporter = Exporter::new(config(), 99 * SECOND);

    let outgoing = exporter.take(
        vec![
            started(),
            model_call(2, Some(usage(100, 20)), None),
            tool_call(3, ToolOutcome::Succeeded),
            finished(TurnOutcome::Completed),
        ],
        113 * SECOND,
    );

    let spans = spans_of(&outgoing);
    let names: Vec<&str> = spans.iter().map(|span| span.name.as_str()).collect();
    assert_eq!(
        names,
        ["chat a-model", "execute_tool read_file", "invoke_agent trogonai"]
    );
    let [chat, tool, turn] = &spans[..] else {
        unreachable!("three spans");
    };
    assert_eq!(chat.kind, span::SpanKind::Client as i32);
    assert_eq!(tool.kind, span::SpanKind::Internal as i32);
    assert_eq!(chat.parent_span_id, vec![1; 8]);
    assert_eq!(tool.parent_span_id, vec![1; 8]);
    assert!(turn.parent_span_id.is_empty());
    assert_eq!(turn.trace_id, vec![7; 16]);
    assert_eq!(turn.start_time_unix_nano, 100 * SECOND);
    assert_eq!(turn.end_time_unix_nano, 112 * SECOND);
    assert_eq!(turn.trace_state, "vendor=opaque");
    assert_eq!(turn.links.len(), 1);
    assert_eq!(turn.links[0].span_id, vec![9; 8]);
    assert_eq!(turn.flags, 0x03);
    assert_eq!(
        string(&turn.attributes, "gen_ai.conversation.id").as_deref(),
        Some("session-1")
    );
    assert_eq!(
        string(&turn.attributes, "gen_ai.agent.version").as_deref(),
        Some(VERSION)
    );
    assert_eq!(string(&chat.attributes, "gen_ai.agent.version"), None);
    assert_eq!(
        string(&turn.attributes, "trogonai.model_profile.id").as_deref(),
        Some(PROFILE)
    );
    assert_eq!(string(&chat.attributes, "trogonai.model_profile.id"), None);
    assert_eq!(
        string(&chat.attributes, "gen_ai.provider.name").as_deref(),
        Some("anthropic")
    );
    assert_eq!(
        attribute(&chat.attributes, "gen_ai.usage.input_tokens"),
        Some(&any_value::Value::IntValue(100))
    );
    assert!(matches!(
        attribute(&chat.attributes, "gen_ai.response.finish_reasons"),
        Some(any_value::Value::ArrayValue(array)) if array.values.len() == 1
    ));
    assert!(chat.events.is_empty(), "first output is a log record, not a span event");
    let logs = ExportLogsServiceRequest::decode(outgoing.logs[0].0.as_slice()).unwrap();
    let first = &logs.resource_logs[0].scope_logs[0].log_records[0];
    assert_eq!(first.event_name, "trogonai.first_output");
    assert_eq!(first.span_id, chat.span_id);
    assert!(chat.status.is_none());
    assert_eq!(
        string(&tool.attributes, "gen_ai.tool.type").as_deref(),
        Some("function")
    );
    assert_eq!(string(&tool.attributes, "gen_ai.skill.name"), None);

    let request = ExportTraceServiceRequest::decode(outgoing.traces[0].0.as_slice()).unwrap();
    let resource = request.resource_spans[0].resource.as_ref().unwrap();
    assert_eq!(
        string(&resource.attributes, "service.name").as_deref(),
        Some("agent-under-test")
    );
    let scope = &request.resource_spans[0].scope_spans[0];
    assert_eq!(scope.scope.as_ref().unwrap().name, "trogonai-harness");
    assert_eq!(scope.schema_url, crate::conventions::SCHEMA_URL);
}

#[test]
fn a_call_that_loaded_a_skill_is_named_for_it_and_carries_its_name() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(vec![skill_call(3, None)], SECOND);

    let spans = spans_of(&outgoing);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "execute_tool skill code-review");
    assert_eq!(
        string(&spans[0].attributes, "gen_ai.skill.name").as_deref(),
        Some("code-review")
    );
    assert_eq!(string(&spans[0].attributes, "gen_ai.skill.resource.name"), None);
    assert_eq!(
        string(&spans[0].attributes, "gen_ai.tool.name").as_deref(),
        Some("skill")
    );
    // The conventions put the skill's name on the span only, not on the metric.
    let metrics = metrics_of(&outgoing);
    let duration = named(&metrics, "gen_ai.execute_tool.duration");
    let Some(metric::Data::Histogram(histogram)) = &duration.data else {
        unreachable!("the duration is a histogram");
    };
    assert!(
        histogram
            .data_points
            .iter()
            .flat_map(|point| &point.attributes)
            .all(|pair| pair.key != "gen_ai.skill.name")
    );
}

#[test]
fn a_read_of_a_skill_resource_is_named_for_the_skill_and_the_resource() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(vec![skill_call(3, Some("references/review_policy.md"))], SECOND);

    let spans = spans_of(&outgoing);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        spans[0].name, "execute_tool skill code-review references/review_policy.md",
        "the conventions' `read_skill_resource` refinement never names it for the skill alone"
    );
    assert_eq!(
        string(&spans[0].attributes, "gen_ai.skill.name").as_deref(),
        Some("code-review")
    );
    assert_eq!(
        string(&spans[0].attributes, "gen_ai.skill.resource.name").as_deref(),
        Some("references/review_policy.md")
    );
}

#[test]
fn a_failed_request_and_a_refused_tool_carry_an_error_status_and_type() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(
        vec![
            model_call(2, None, Some(ModelCallFailure::RateLimited)),
            tool_call(3, ToolOutcome::Rejected),
        ],
        SECOND,
    );

    for one in spans_of(&outgoing) {
        assert_eq!(
            one.status.as_ref().map(|status| status.code),
            Some(status::StatusCode::Error as i32),
            "{}",
            one.name
        );
        assert!(string(&one.attributes, "error.type").is_some());
    }
}

#[test]
fn counts_keep_climbing_across_exports_from_one_start_time() {
    let mut exporter = Exporter::new(config(), 50 * SECOND);
    let _ = exporter.take(vec![model_call(2, Some(usage(100, 20)), None)], 60 * SECOND);

    let outgoing = exporter.take(vec![model_call(3, Some(usage(40, 5)), None)], 70 * SECOND);

    let metrics = metrics_of(&outgoing);
    assert_eq!(
        counter_total(named(&metrics, "gen_ai.client.inference.usage.input_tokens")),
        140
    );
    assert_eq!(
        counter_total(named(&metrics, "gen_ai.client.inference.usage.output_tokens")),
        25
    );
    assert_eq!(counter_total(named(&metrics, "trogonai.inference.billed")), 3_000);
    let Some(metric::Data::Histogram(durations)) = &named(&metrics, "gen_ai.client.operation.duration").data else {
        panic!("duration is a histogram");
    };
    assert_eq!(
        durations.aggregation_temporality,
        AggregationTemporality::Cumulative as i32
    );
    let point = &durations.data_points[0];
    assert_eq!(point.count, 2);
    assert_eq!(point.bucket_counts.iter().sum::<u64>(), 2);
    assert_eq!(point.bucket_counts.len(), point.explicit_bounds.len() + 1);
    assert_eq!(point.start_time_unix_nano, 50 * SECOND);
    assert_eq!(point.time_unix_nano, 70 * SECOND);
    assert_eq!(point.sum, Some(1.0));
}

#[test]
fn a_request_without_reported_usage_is_unreported_and_spends_no_tokens() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(vec![model_call(2, None, None)], SECOND);

    let metrics = metrics_of(&outgoing);
    assert_eq!(counter_total(named(&metrics, "trogonai.inference.unreported_usage")), 1);
    assert!(
        metrics
            .iter()
            .all(|metric| metric.name != "gen_ai.client.inference.usage.input_tokens")
    );
}

#[test]
fn no_metric_is_labelled_with_a_session() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(
        vec![
            started(),
            model_call(2, Some(usage(1, 1)), None),
            tool_call(3, ToolOutcome::Succeeded),
            finished(TurnOutcome::Completed),
        ],
        SECOND,
    );

    let metrics = metrics_of(&outgoing);
    for metric in &metrics {
        let attributes: Vec<&KeyValue> = match &metric.data {
            Some(metric::Data::Sum(sum)) => sum.data_points.iter().flat_map(|point| &point.attributes).collect(),
            Some(metric::Data::Histogram(histogram)) => histogram
                .data_points
                .iter()
                .flat_map(|point| &point.attributes)
                .collect(),
            _ => Vec::new(),
        };
        assert!(
            attributes
                .iter()
                .all(|pair| pair.key != "gen_ai.conversation.id" && pair.key != "trogonai.turn.number"),
            "{} carries a per-session label",
            metric.name
        );
    }
}

#[test]
fn a_turn_still_open_at_shutdown_is_closed_as_abandoned() {
    let mut exporter = Exporter::new(config(), 0);
    let _ = exporter.take(vec![started()], 101 * SECOND);

    let outgoing = exporter.close(130 * SECOND);

    let spans = spans_of(&outgoing);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].end_time_unix_nano, 130 * SECOND);
    assert_eq!(
        attribute(&spans[0].attributes, "trogonai.turn.abandoned"),
        Some(&any_value::Value::BoolValue(true))
    );
    assert_eq!(
        string(&spans[0].attributes, "gen_ai.agent.version").as_deref(),
        Some(VERSION)
    );
    assert_eq!(
        string(&spans[0].attributes, "trogonai.model_profile.id").as_deref(),
        Some(PROFILE)
    );
    assert!(spans_of(&exporter.close(131 * SECOND)).is_empty());
}

#[test]
fn a_turn_under_no_served_definition_names_no_agent_version() {
    let mut exporter = Exporter::new(config(), 0);
    let Record::TurnFinished(turn) = finished(TurnOutcome::Completed) else {
        unreachable!("a finished turn");
    };

    let outgoing = exporter.take(
        vec![Record::TurnFinished(TurnFinished {
            agent_version: None,
            ..turn
        })],
        113 * SECOND,
    );

    let spans = spans_of(&outgoing);
    assert_eq!(spans.len(), 1);
    assert_eq!(string(&spans[0].attributes, "gen_ai.agent.version"), None);
}

#[test]
fn a_turn_whose_opening_was_never_seen_still_names_its_model_profile() {
    let mut exporter = Exporter::new(config(), 0);
    let Record::TurnFinished(turn) = finished(TurnOutcome::Completed) else {
        unreachable!("a finished turn");
    };

    let outgoing = exporter.take(
        vec![Record::TurnFinished(TurnFinished {
            model_profile: Some("model/zai/glm-5.2".to_owned()),
            ..turn
        })],
        113 * SECOND,
    );

    let spans = spans_of(&outgoing);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        string(&spans[0].attributes, "trogonai.model_profile.id").as_deref(),
        Some("model/zai/glm-5.2")
    );
}

#[test]
fn a_signal_without_an_endpoint_is_not_sent() {
    let mut only_metrics = config();
    only_metrics.traces_endpoint = None;
    let mut exporter = Exporter::new(only_metrics, 0);

    let outgoing = exporter.take(vec![model_call(2, Some(usage(1, 1)), None)], SECOND);

    assert!(outgoing.traces.is_empty());
    assert!(outgoing.metrics.is_some());
}

#[test]
fn a_large_batch_is_split_across_requests() {
    let mut exporter = Exporter::new(config(), 0);
    let batch = (0..SPANS_PER_REQUEST + 1)
        .map(|_| tool_call(3, ToolOutcome::Succeeded))
        .collect();

    let outgoing = exporter.take(batch, SECOND);

    assert_eq!(outgoing.traces.len(), 2);
    assert_eq!(outgoing.traces[1].1, 1);
}

#[test]
fn an_endpoint_must_be_an_absolute_http_url_without_credentials() {
    let endpoint = Endpoint::parse("https://otel.example:4318/v1/metrics").unwrap();
    assert!(endpoint.secure);
    assert_eq!(endpoint.authority, "otel.example:4318");
    assert_eq!(endpoint.path, "/v1/metrics");
    assert_eq!(Endpoint::parse("http://127.0.0.1").unwrap().path, "/");
    assert!(Endpoint::parse("otel.example/v1/metrics").is_err());
    assert!(Endpoint::parse("https://user:secret@otel.example/").is_err());
    assert!(Endpoint::parse("ftp://otel.example/").is_err());
}

#[test]
fn shutdown_sends_the_metrics_only_when_they_changed_since_last_accepted() {
    let mut exporter = Exporter::new(config(), 0);
    let _ = exporter.take(vec![model_call(2, Some(usage(1, 1)), None)], SECOND);
    exporter.metrics_accepted();

    assert!(exporter.close(2 * SECOND).metrics.is_none());

    let mut changed = Exporter::new(config(), 0);
    let _ = changed.take(vec![model_call(2, Some(usage(1, 1)), None)], SECOND);
    assert!(changed.close(2 * SECOND).metrics.is_some());
}

#[test]
fn every_periodic_send_carries_the_metrics_so_a_series_never_goes_stale() {
    let mut exporter = Exporter::new(config(), 0);
    let _ = exporter.take(vec![model_call(2, Some(usage(1, 1)), None)], SECOND);
    exporter.metrics_accepted();

    assert!(exporter.take(Vec::new(), 2 * SECOND).metrics.is_some());
}

fn network_call(status: Option<u16>, failure: Option<&str>) -> Record {
    Record::NetworkCall(NetworkCall {
        span: SpanPosition {
            context: context(5),
            parent: Some([3; 8]),
        },
        scope: scope(),
        started_at: 102 * SECOND,
        duration: SECOND / 4,
        kind: NetworkCallKind::WebFetch,
        status,
        failure: failure.map(str::to_owned),
    })
}

fn histogram_count(metric: &Metric) -> u64 {
    let Some(metric::Data::Histogram(histogram)) = &metric.data else {
        panic!("{} is not a histogram", metric.name);
    };
    histogram.data_points.iter().map(|point| point.count).sum()
}

#[test]
fn a_tools_request_is_a_client_span_under_its_call_and_counts_as_an_http_request() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(
        vec![
            tool_call(3, ToolOutcome::Succeeded),
            network_call(Some(200), None),
            network_call(Some(503), None),
            network_call(None, Some("Timeout")),
        ],
        SECOND,
    );

    let spans = spans_of(&outgoing);
    let requests: Vec<&ProtoSpan> = spans.iter().filter(|span| span.name == "web_fetch").collect();
    assert_eq!(requests.len(), 3, "{spans:?}");
    assert!(requests.iter().all(|span| span.kind == span::SpanKind::Client as i32
        && span.parent_span_id == vec![3; 8]
        && string(&span.attributes, "trogonai.network.kind").as_deref() == Some("web_fetch")));
    let errors: Vec<Option<String>> = requests
        .iter()
        .map(|span| string(&span.attributes, "error.type"))
        .collect();
    assert_eq!(errors, [None, Some("503".to_owned()), Some("Timeout".to_owned())]);

    let metrics = metrics_of(&outgoing);
    assert_eq!(histogram_count(named(&metrics, "http.client.request.duration")), 3);
}

fn context_rule() -> Record {
    Record::ContextRule(ContextRule {
        within: context(1),
        scope: scope(),
        at: 100 * SECOND,
        path: "AGENTS.md".to_owned(),
        rule_scope: Some("workspace"),
        load_reason: "turn_start",
        action: "loaded",
        omission_reason: None,
        bytes: Some(10),
        observed_bytes: None,
        revision: Some("00".repeat(32)),
    })
}

#[test]
fn an_instruction_file_event_goes_out_as_a_log_record_and_adds_no_span_or_metric() {
    let mut exporter = Exporter::new(config(), 0);

    let outgoing = exporter.take(vec![context_rule(), context_rule()], SECOND);

    assert_eq!(outgoing.logs.len(), 1);
    assert_eq!(outgoing.logs[0].1, 2);
    assert!(spans_of(&outgoing).is_empty());
    assert!(outgoing.metrics.is_none(), "an event counts nothing");
}

#[test]
fn events_are_not_sent_without_a_logs_endpoint() {
    let mut exporter = Exporter::new(
        Config {
            logs_endpoint: None,
            ..config()
        },
        0,
    );

    assert!(exporter.take(vec![context_rule()], SECOND).logs.is_empty());
}
