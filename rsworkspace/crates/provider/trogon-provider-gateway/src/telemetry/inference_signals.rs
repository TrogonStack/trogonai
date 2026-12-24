use super::{OUTCOME, constants::SCOPE, responses::Outcome};
use opentelemetry::{
    Context, KeyValue,
    logs::{LogRecord, Logger, Severity},
    metrics::{Counter, Histogram, Meter},
    trace::TraceContextExt,
};
use opentelemetry_sdk::logs::SdkLogger;
use trogon_semconv::{attribute, metric};

pub(super) struct Signals {
    pub http: Histogram<f64>,
    pub duration: Histogram<f64>,
    pub first_chunk: Histogram<f64>,
    pub output_chunk: Histogram<f64>,
    input: Counter<u64>,
    output: Counter<u64>,
    cached: Counter<u64>,
    reasoning: Counter<u64>,
    logger: Option<SdkLogger>,
}

impl Signals {
    pub fn new(meter: Meter) -> Self {
        Self {
            http: metric::build_http_server_request_duration(&meter),
            duration: metric::build_gen_ai_client_inference_duration(&meter),
            first_chunk: metric::build_gen_ai_client_inference_time_to_first_chunk(&meter),
            output_chunk: metric::build_gen_ai_client_inference_time_per_output_chunk(&meter),
            input: metric::build_gen_ai_client_inference_usage_input_tokens(&meter),
            output: metric::build_gen_ai_client_inference_usage_output_tokens(&meter),
            cached: metric::build_gen_ai_client_inference_usage_cache_read_input_tokens(&meter),
            reasoning: metric::build_gen_ai_client_inference_usage_reasoning_output_tokens(&meter),
            logger: trogon_telemetry::logger(SCOPE),
        }
    }

    pub fn usage(&self, context: &Context, outcome: &Outcome, attributes: &[KeyValue]) {
        for (key, count, counter) in [
            (attribute::GEN_AI_USAGE_INPUT_TOKENS, outcome.input_tokens, &self.input),
            (
                attribute::GEN_AI_USAGE_OUTPUT_TOKENS,
                outcome.output_tokens,
                &self.output,
            ),
            (
                attribute::GEN_AI_USAGE_CACHE_READ_INPUT_TOKENS,
                outcome.cache_read_tokens.filter(|n| *n > 0),
                &self.cached,
            ),
            (
                attribute::GEN_AI_USAGE_REASONING_OUTPUT_TOKENS,
                outcome.reasoning_tokens.filter(|n| *n > 0),
                &self.reasoning,
            ),
        ] {
            if let Some(value) = count
                && let Ok(positive) = u64::try_from(value)
            {
                context.span().set_attribute(KeyValue::new(key, value));
                counter.add(positive, attributes);
            }
        }
    }

    pub fn log(&self, context: &Context, outcome: &'static str) {
        let Some(logger) = &self.logger else { return };
        let span = context.span();
        let id = span.span_context();
        if !id.is_valid() || !id.is_sampled() {
            return;
        }
        let mut record = logger.create_log_record();
        record.set_trace_context(id.trace_id(), id.span_id(), Some(id.trace_flags()));
        record.set_body("gateway request finished".into());
        record.set_severity_number(Severity::Info);
        record.add_attribute(OUTCOME, outcome);
        logger.emit(record);
    }
}
