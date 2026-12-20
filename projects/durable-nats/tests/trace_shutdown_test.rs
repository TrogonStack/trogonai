use std::{sync::mpsc, time::Duration};

use opentelemetry::Context;
use opentelemetry_sdk::{
    error::{OTelSdkError, OTelSdkResult},
    trace::{SdkTracerProvider, Span, SpanData, SpanProcessor},
};

#[derive(Debug)]
struct StalledCollector(mpsc::Sender<Duration>);

impl SpanProcessor for StalledCollector {
    fn on_start(&self, _: &mut Span, _: &Context) {}
    fn on_end(&self, _: SpanData) {}
    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.send(timeout).unwrap();
        Err(OTelSdkError::Timeout(timeout))
    }
}

#[test]
fn trace_shutdown_limits_the_final_flush_and_tolerates_timeout() {
    let (tx, rx) = mpsc::channel();
    let provider = SdkTracerProvider::builder()
        .with_span_processor(StalledCollector(tx))
        .build();
    durable_nats_tracing::shutdown(Some(provider));
    assert_eq!(rx.try_recv().unwrap(), Duration::from_secs(1));
}
