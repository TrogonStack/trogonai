use std::time::Duration;

use opentelemetry_sdk::trace::SdkTracerProvider;

/// Give the final trace batch a short grace period without changing the command outcome.
pub fn shutdown(provider: Option<SdkTracerProvider>) {
    let Some(provider) = provider else { return };
    if provider
        .shutdown_with_timeout(Duration::from_secs(1))
        .is_err()
    {
        eprintln!("failed to flush OTLP traces");
    }
}
