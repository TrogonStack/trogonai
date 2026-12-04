use super::*;
use std::io;
use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tracing::{
    Event, Metadata, Subscriber,
    span::{Attributes, Id, Record},
};

#[derive(Debug, thiserror::Error)]
#[error("synthetic compute failure")]
struct SyntheticComputeError;

struct Capture(Arc<AtomicUsize>);

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let fields = event.metadata().fields();
        if event.metadata().level() == &tracing::Level::ERROR
            && fields.field("request_id").is_some()
            && fields.field("operation").is_some()
            && fields.field("error").is_some()
        {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

#[test]
fn compute_failure_reaches_the_current_structured_subscriber() {
    let count = Arc::new(AtomicUsize::new(0));
    tracing::subscriber::with_default(Capture(count.clone()), || {
        compute_request_failure(7, 3, &SyntheticComputeError)
    });
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn opt_in_compute_failure_remains_visible_without_subscriber() -> io::Result<()> {
    if SystemEnv.var_os("TROGON_COMPUTE_DIAGNOSTIC_TEST_CHILD").is_some() {
        assert!(compute_diagnostics_enabled());
        compute_request_failure(7, 3, &SyntheticComputeError);
        return Ok(());
    }
    let output = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "telemetry::tests::opt_in_compute_failure_remains_visible_without_subscriber",
            "--nocapture",
        ])
        .env("TROGON_COMPUTE_DIAGNOSTIC_TEST_CHILD", "1")
        .env("SANDBOX_COMPUTE_DIAGNOSTICS", "1")
        .output()?;
    assert!(output.status.success());
    assert!(
        output
            .stderr
            .windows(b"sandbox compute request failure: id=7 operation=3 error=SyntheticComputeError\n".len())
            .any(|window| window == b"sandbox compute request failure: id=7 operation=3 error=SyntheticComputeError\n")
    );
    Ok(())
}
