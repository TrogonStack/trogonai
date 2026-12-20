use opentelemetry::{
    trace::{Link, SpanKind, TraceContextExt, TraceId},
    Context, KeyValue,
};
use opentelemetry_sdk::trace::{
    IdGenerator, ParentBasedSampler, RandomIdGenerator, SamplingResult, ShouldSample,
};

/// Apply the operator's root policy once per inbound request. Local children
/// inherit that decision, even when the supplied parent disagrees.
pub fn local_sampling(root: Box<dyn ShouldSample>) -> ParentBasedSampler {
    let inbound = Inbound(root.clone());
    ParentBasedSampler::new(root)
        .with_remote_parent_sampled(inbound.clone())
        .with_remote_parent_not_sampled(inbound)
}

#[derive(Clone, Debug)]
struct Inbound(Box<dyn ShouldSample>);

impl ShouldSample for Inbound {
    fn should_sample(
        &self,
        parent: Option<&Context>,
        _: TraceId,
        name: &str,
        kind: &SpanKind,
        attributes: &[KeyValue],
        links: &[Link],
    ) -> SamplingResult {
        // A caller can choose both the sampled bit and a trace ID that wins
        // ratio sampling. Use local randomness only for the sampling decision.
        let mut result = self.0.should_sample(
            None,
            RandomIdGenerator::default().new_trace_id(),
            name,
            kind,
            attributes,
            links,
        );
        if let Some(parent) = parent {
            result.trace_state = parent.span().span_context().trace_state().clone();
        }
        result
    }
}
