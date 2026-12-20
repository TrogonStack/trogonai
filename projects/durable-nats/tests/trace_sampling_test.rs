use opentelemetry::trace::{
    Span, SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState, Tracer,
    TracerProvider,
};
use opentelemetry::Context;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};

#[test]
fn remote_flags_cannot_override_local_sampling() {
    for (root, expected) in [(Sampler::AlwaysOn, true), (Sampler::AlwaysOff, false)] {
        let policy = Sampler::ParentBased(Box::new(root));
        let provider = SdkTracerProvider::builder()
            .with_sampler(durable_nats_tracing::local_sampling(Box::new(policy)))
            .build();
        let tracer = provider.tracer("test");
        for flags in [TraceFlags::SAMPLED, TraceFlags::default()] {
            let remote = SpanContext::new(
                TraceId::from(1_u128),
                SpanId::from(2_u64),
                flags,
                true,
                TraceState::from_key_value([("fixture", "remote")]).unwrap(),
            );
            let parent = Context::new().with_remote_span_context(remote.clone());
            let request = tracer.start_with_context("request", &parent);
            assert_eq!(request.is_recording(), expected);
            assert_eq!(request.span_context().trace_id(), remote.trace_id());
            assert_eq!(request.span_context().trace_state(), remote.trace_state());
            let child = tracer.start_with_context("load state", &Context::new().with_span(request));
            assert_eq!(child.is_recording(), expected);
        }
    }
}
