use std::sync::Mutex;

use super::*;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use trogonai_harness_host::Clock;

struct Recording {
    events: Mutex<Vec<(String, bool, String)>>,
}

impl Recording {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn lines(&self) -> Vec<(String, bool, String)> {
        self.events.lock().expect("recording lock").clone()
    }
}

impl CompactionJournal for Recording {
    fn record_compaction(&self, record: CompactionRecord<'_>) {
        self.events.lock().expect("recording lock").push((
            record.name.to_owned(),
            record.failed,
            record.detail.to_owned(),
        ));
    }
}

#[test]
fn provider_error_details_are_masked_and_control_bytes_are_neutralized() {
    let detail = safe_provider_error_detail("bad\r\nSECRET=sk-abcdefghijklmnop");
    assert!(!detail.contains('\r'));
    assert!(!detail.contains('\n'));
    assert!(detail.contains("[redacted]"));
}

#[test]
fn failures_mark_the_ring_entry_and_still_emit_trace_events() {
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }

        fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
    }

    struct CapturingTraceSink {
        written: Mutex<String>,
    }

    impl trogonai_harness_host::trace::TraceSink for CapturingTraceSink {
        fn write_line(&self, line: &str) {
            self.written.lock().expect("trace lock").push_str(line);
            self.written.lock().expect("trace lock").push('\n');
        }
    }

    let journal = Recording::new();
    let sink = Arc::new(CapturingTraceSink {
        written: Mutex::new(String::new()),
    });
    let tracer = Tracer::new(Arc::new(FixedClock)).with_sink(sink.clone());
    trace_compaction_failure(
        Some(&journal),
        &tracer,
        None,
        TraceContext::new(),
        "retention_exhausted",
        "estimated_tokens=59000",
    );
    let lines = journal.lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].1);
    assert!(
        sink.written
            .lock()
            .expect("trace lock")
            .contains("event=retention_exhausted")
    );
}
