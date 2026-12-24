//! Cumulative metrics counted from records, and the request that carries them.
//!
//! Cumulative rather than delta because a Prometheus-style backend stores
//! only cumulative series: a delta stream would need a converter at the
//! collector. Every point carries the time this exporter started counting, so
//! a backend sees a new process as a reset rather than a drop.

use std::collections::BTreeMap;

use crate::conventions as names;
use crate::model::{ModelCall, NetworkCall, ToolCall, TurnFinished};
use crate::otlp::{self, Attribute};
use crate::proto::Writer;

/// A metric the exporter keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Metric {
    OperationDuration,
    InputTokens,
    OutputTokens,
    CacheReadTokens,
    CacheWriteTokens,
    ReasoningTokens,
    ToolDuration,
    NetworkDuration,
    TurnDuration,
    Billed,
    UnreportedUsage,
}

/// How a metric aggregates.
enum Shape {
    /// A monotonic sum of integers.
    Counter,
    /// A histogram over these boundaries.
    Histogram(&'static [f64]),
}

impl Metric {
    const fn name(self) -> &'static str {
        match self {
            Self::OperationDuration => names::METRIC_GEN_AI_CLIENT_OPERATION_DURATION,
            Self::InputTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_INPUT_TOKENS,
            Self::OutputTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_OUTPUT_TOKENS,
            Self::CacheReadTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_CACHE_READ_INPUT_TOKENS,
            Self::CacheWriteTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_CACHE_WRITE_INPUT_TOKENS,
            Self::ReasoningTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_REASONING_OUTPUT_TOKENS,
            Self::ToolDuration => names::METRIC_GEN_AI_EXECUTE_TOOL_DURATION,
            Self::NetworkDuration => names::METRIC_HTTP_CLIENT_REQUEST_DURATION,
            Self::TurnDuration => names::METRIC_GEN_AI_INVOKE_AGENT_DURATION,
            Self::Billed => names::METRIC_TROGONAI_INFERENCE_BILLED,
            Self::UnreportedUsage => names::METRIC_TROGONAI_INFERENCE_UNREPORTED_USAGE,
        }
    }

    const fn unit(self) -> &'static str {
        match self {
            Self::OperationDuration => names::METRIC_GEN_AI_CLIENT_OPERATION_DURATION_UNIT,
            Self::InputTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_INPUT_TOKENS_UNIT,
            Self::OutputTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_OUTPUT_TOKENS_UNIT,
            Self::CacheReadTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_CACHE_READ_INPUT_TOKENS_UNIT,
            Self::CacheWriteTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_CACHE_WRITE_INPUT_TOKENS_UNIT,
            Self::ReasoningTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_REASONING_OUTPUT_TOKENS_UNIT,
            Self::ToolDuration => names::METRIC_GEN_AI_EXECUTE_TOOL_DURATION_UNIT,
            Self::NetworkDuration => names::METRIC_HTTP_CLIENT_REQUEST_DURATION_UNIT,
            Self::TurnDuration => names::METRIC_GEN_AI_INVOKE_AGENT_DURATION_UNIT,
            Self::Billed => names::METRIC_TROGONAI_INFERENCE_BILLED_UNIT,
            Self::UnreportedUsage => names::METRIC_TROGONAI_INFERENCE_UNREPORTED_USAGE_UNIT,
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::OperationDuration => names::METRIC_GEN_AI_CLIENT_OPERATION_DURATION_BRIEF,
            Self::InputTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_INPUT_TOKENS_BRIEF,
            Self::OutputTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_OUTPUT_TOKENS_BRIEF,
            Self::CacheReadTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_CACHE_READ_INPUT_TOKENS_BRIEF,
            Self::CacheWriteTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_CACHE_WRITE_INPUT_TOKENS_BRIEF,
            Self::ReasoningTokens => names::METRIC_GEN_AI_CLIENT_INFERENCE_USAGE_REASONING_OUTPUT_TOKENS_BRIEF,
            Self::ToolDuration => names::METRIC_GEN_AI_EXECUTE_TOOL_DURATION_BRIEF,
            Self::NetworkDuration => names::METRIC_HTTP_CLIENT_REQUEST_DURATION_BRIEF,
            Self::TurnDuration => names::METRIC_GEN_AI_INVOKE_AGENT_DURATION_BRIEF,
            Self::Billed => names::METRIC_TROGONAI_INFERENCE_BILLED_BRIEF,
            Self::UnreportedUsage => names::METRIC_TROGONAI_INFERENCE_UNREPORTED_USAGE_BRIEF,
        }
    }

    const fn shape(self) -> Shape {
        match self {
            Self::OperationDuration => Shape::Histogram(&names::METRIC_GEN_AI_CLIENT_OPERATION_DURATION_BOUNDARIES),
            Self::ToolDuration => Shape::Histogram(&names::METRIC_GEN_AI_EXECUTE_TOOL_DURATION_BOUNDARIES),
            Self::NetworkDuration => Shape::Histogram(&names::METRIC_HTTP_CLIENT_REQUEST_DURATION_BOUNDARIES),
            Self::TurnDuration => Shape::Histogram(&names::METRIC_GEN_AI_INVOKE_AGENT_DURATION_BOUNDARIES),
            _ => Shape::Counter,
        }
    }
}

/// One histogram series.
#[derive(Debug, Clone, PartialEq)]
struct Histogram {
    buckets: Vec<u64>,
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
}

impl Histogram {
    fn new(boundaries: &[f64]) -> Self {
        Self {
            buckets: vec![0; boundaries.len() + 1],
            count: 0,
            sum: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        }
    }

    fn record(&mut self, boundaries: &[f64], value: f64) {
        // OTLP's explicit buckets are upper-inclusive: `(b[i-1], b[i]]`.
        let bucket = boundaries
            .iter()
            .position(|bound| value <= *bound)
            .unwrap_or(boundaries.len());
        self.buckets[bucket] += 1;
        self.count += 1;
        self.sum += value;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
    }
}

/// A series: a metric and its sorted attributes.
type Series = (Metric, Vec<Attribute>);

/// Every series counted since the exporter started.
#[derive(Debug, Default)]
pub struct Metrics {
    counters: BTreeMap<Series, u64>,
    histograms: BTreeMap<Series, Histogram>,
}

fn seconds(nanos: u64) -> f64 {
    // Durations are far below 2^52 nanoseconds, where `f64` stays exact.
    #[allow(clippy::cast_precision_loss)]
    let seconds = nanos as f64 / 1e9;
    seconds
}

fn sorted(mut attributes: Vec<Attribute>) -> Vec<Attribute> {
    attributes.sort();
    attributes
}

impl Metrics {
    /// Nothing counted yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn add(&mut self, metric: Metric, attributes: Vec<Attribute>, value: u64) {
        *self.counters.entry((metric, sorted(attributes))).or_insert(0) += value;
    }

    fn observe(&mut self, metric: Metric, attributes: Vec<Attribute>, value: f64) {
        let Shape::Histogram(boundaries) = metric.shape() else {
            return;
        };
        self.histograms
            .entry((metric, sorted(attributes)))
            .or_insert_with(|| Histogram::new(boundaries))
            .record(boundaries, value);
    }

    /// Counts one model request.
    pub fn model_call(&mut self, call: &ModelCall) {
        let mut base = vec![Attribute::str(
            names::GEN_AI_REQUEST_MODEL,
            call.requested_model.clone(),
        )];
        if let Some(provider) = &call.provider {
            base.push(Attribute::str(names::GEN_AI_PROVIDER_NAME, provider.clone()));
        }
        let mut operation = base.clone();
        operation.push(Attribute::str(
            names::GEN_AI_OPERATION_NAME,
            names::GEN_AI_OPERATION_NAME_CHAT,
        ));
        operation.push(Attribute::str(names::TROGONAI_MODEL_PURPOSE, call.purpose.as_str()));
        let mut duration = operation.clone();
        if let Some(failure) = call.failure {
            duration.push(Attribute::str(names::ERROR_TYPE, failure.as_str()));
        }
        self.observe(Metric::OperationDuration, duration, seconds(call.duration));

        let Some(usage) = call.usage else {
            self.add(Metric::UnreportedUsage, base, 1);
            return;
        };
        let mut tokens = operation;
        tokens.push(Attribute::str(
            names::GEN_AI_TOKEN_MODALITY,
            names::GEN_AI_TOKEN_MODALITY_TEXT,
        ));
        for (metric, count) in [
            (Metric::InputTokens, usage.input),
            (Metric::OutputTokens, usage.output),
            (Metric::CacheReadTokens, usage.cache_read),
            (Metric::CacheWriteTokens, usage.cache_write),
            (Metric::ReasoningTokens, usage.reasoning),
        ] {
            if let Some(count) = count {
                self.add(metric, tokens.clone(), count);
            }
        }
        if let Some(billed) = usage.charged_micros {
            self.add(Metric::Billed, base, billed);
        }
    }

    /// Counts one tool call.
    pub fn tool_call(&mut self, call: &ToolCall) {
        let mut attributes = vec![
            Attribute::str(names::GEN_AI_TOOL_NAME, call.tool.clone()),
            Attribute::str(names::GEN_AI_TOOL_TYPE, call.kind.as_str()),
        ];
        if let Some(error) = call.outcome.error_type() {
            attributes.push(Attribute::str(names::ERROR_TYPE, error));
        }
        self.observe(Metric::ToolDuration, attributes, seconds(call.duration));
    }

    /// Counts one HTTP request a tool sent.
    pub fn network_call(&mut self, call: &NetworkCall) {
        let mut attributes = vec![Attribute::str(names::TROGONAI_NETWORK_KIND, call.kind.as_str())];
        if let Some(status) = call.status {
            attributes.push(Attribute::int(names::HTTP_RESPONSE_STATUS_CODE, u64::from(status)));
        }
        if let Some(error) = call.error_type() {
            attributes.push(Attribute::str(names::ERROR_TYPE, error));
        }
        self.observe(Metric::NetworkDuration, attributes, seconds(call.duration));
    }

    /// Counts one finished turn.
    pub fn turn(&mut self, turn: &TurnFinished, agent: &str) {
        let attributes = vec![
            Attribute::str(names::GEN_AI_AGENT_NAME, agent),
            Attribute::str(names::TROGONAI_TURN_OUTCOME, turn.outcome.as_str()),
        ];
        self.observe(Metric::TurnDuration, attributes, seconds(turn.duration));
    }

    /// How many points a request would carry.
    #[must_use]
    pub fn points(&self) -> usize {
        self.counters.len() + self.histograms.len()
    }

    /// `ExportMetricsServiceRequest` with every series, as of `now`, counted
    /// from `start`. `None` when nothing has been counted.
    ///
    /// `ExportMetricsServiceRequest`: resource_metrics 1. `ResourceMetrics`:
    /// resource 1, scope_metrics 2. `ScopeMetrics`: scope 1, metrics 2,
    /// schema_url 3. `Metric`: name 1, description 2, unit 3, sum 7,
    /// histogram 9.
    #[must_use]
    pub fn request(&self, resource_attributes: &[Attribute], start: u64, now: u64) -> Option<Vec<u8>> {
        if self.points() == 0 {
            return None;
        }
        let mut by_metric: BTreeMap<Metric, Writer> = BTreeMap::new();
        for ((metric, attributes), value) in &self.counters {
            // `NumberDataPoint`: start 2, time 3, as_int 6, attributes 7.
            let mut point = Writer::new();
            point.fixed64(2, start);
            point.fixed64(3, now);
            point.fixed64_always(6, *value);
            otlp::attributes(&mut point, 7, attributes);
            by_metric.entry(*metric).or_default().message(1, point);
        }
        for ((metric, attributes), histogram) in &self.histograms {
            let Shape::Histogram(boundaries) = metric.shape() else {
                continue;
            };
            // `HistogramDataPoint`: start 2, time 3, count 4, sum 5,
            // bucket_counts 6, explicit_bounds 7, attributes 9, min 11, max 12.
            let mut point = Writer::new();
            point.fixed64(2, start);
            point.fixed64(3, now);
            point.fixed64_always(4, histogram.count);
            point.double(5, histogram.sum);
            point.packed_fixed64(6, &histogram.buckets);
            point.packed_double(7, boundaries);
            otlp::attributes(&mut point, 9, attributes);
            point.double(11, histogram.min);
            point.double(12, histogram.max);
            by_metric.entry(*metric).or_default().message(1, point);
        }
        let mut scope_metrics = Writer::new();
        scope_metrics.message(1, otlp::scope());
        for (metric, points) in by_metric {
            let mut written = Writer::new();
            written.string(1, metric.name());
            written.string(2, metric.description());
            written.string(3, metric.unit());
            let mut data = points;
            // Both `Sum` and `Histogram`: aggregation_temporality 2, where 2 is
            // CUMULATIVE. `Sum` also: is_monotonic 3.
            data.varint(2, 2);
            match metric.shape() {
                Shape::Counter => {
                    data.boolean(3, true);
                    written.message(7, data);
                }
                Shape::Histogram(_) => written.message(9, data),
            }
            scope_metrics.message(2, written);
        }
        scope_metrics.string(3, otlp::schema_url());
        let mut resource_metrics = Writer::new();
        resource_metrics.message(1, otlp::resource(resource_attributes));
        resource_metrics.message(2, scope_metrics);
        let mut request = Writer::new();
        request.message(1, resource_metrics);
        Some(request.finish())
    }
}
