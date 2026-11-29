use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::CapturingTraceSink;

use super::*;

#[test]
fn a_cleanup_failure_is_recorded_with_its_backend_stage_and_error() {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::new(Arc::new(FixedClock::new())).with_sink(sink.clone()));

    log_cleanup_failure(&tracer, "0123456789abcdef", "socket", &"the socket vanished");

    let lines = sink.lines();
    assert_eq!(1, lines.len());
    assert!(lines[0].contains("backend=0123456789abcdef"));
    assert!(lines[0].contains("stage=socket"));
    assert!(lines[0].contains("err=the socket vanished"));
}
