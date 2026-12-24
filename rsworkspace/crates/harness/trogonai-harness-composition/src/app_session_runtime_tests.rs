use std::num::NonZeroU16;

use trogonai_harness_session::EventIdentifier;
use trogonai_harness_session::resume_view::{Boundary, Capture, View};

use trogonai_harness_types::SessionId;

use super::*;
use std::sync::{Arc, Mutex};
use trogonai_harness_host::terminal::{NoTerminalTitle, TerminalTitle};
use trogonai_harness_types::{PersistedToolStatus, ToolCall, ToolCallId, ToolName};

#[test]
fn worker_wait_times_out_at_the_upstream_bound() {
    assert!(!live_session_worker_wait_timed_out(Duration::from_millis(4_999)));
    assert!(live_session_worker_wait_timed_out(Duration::from_millis(5_000)));
}

struct ViewSurface(Vec<String>);

impl ResumeViewSurface for ViewSurface {
    fn append_cached_view(&mut self, text: &str) -> u32 {
        self.0.push(text.to_owned());
        7
    }
}

#[test]
fn sync_terminal_title_prefers_session_title_then_uses_build_and_workspace() {
    #[derive(Default)]
    struct Recorded {
        labels: Mutex<Vec<String>>,
    }

    impl TerminalTitle for Recorded {
        fn set_model(&self, model: &ModelId) {
            self.labels
                .lock()
                .expect("not poisoned")
                .push(model.as_str().to_owned());
        }

        fn clear(&self) {
            self.labels.lock().expect("not poisoned").clear();
        }
    }

    let recorded = Arc::new(Recorded::default());
    sync_terminal_title(
        Some("deploy pipeline fix"),
        Path::new("/workspace"),
        "9.9.9",
        recorded.as_ref(),
    );
    assert_eq!(
        &*recorded.labels.lock().expect("not poisoned"),
        &["deploy pipeline fix".to_owned()]
    );

    let fallback = Arc::new(Recorded::default());
    sync_terminal_title(None, Path::new("/tmp/project"), "1.2.3", fallback.as_ref());
    assert_eq!(
        &*fallback.labels.lock().expect("not poisoned"),
        &["v1.2.3 | project".to_owned()]
    );

    NoTerminalTitle.set_model(&ModelId::new("ignored").expect("label"));
}

#[test]
fn only_an_exact_complete_same_size_resume_view_is_painted() {
    let view = View {
        session_id: SessionId::new("session").expect("session id"),
        boundary: Boundary {
            log_generation: EventIdentifier::from_bytes([1; EventIdentifier::BYTES]),
            seq: 1,
            event_log_bytes: 10,
        },
        capture: Capture {
            terminal_rows: NonZeroU16::new(24).unwrap(),
            terminal_cols: NonZeroU16::new(80).unwrap(),
            complete: true,
        },
        text: "cached".to_owned(),
    };
    let mut surface = ViewSurface(Vec::new());

    let staged = AppSessionRuntime::stage_resume_view(LoadOutcome::Exact(view.clone()), 24, 80, &mut surface);
    assert_eq!(staged.stage, ResumeViewStage::Ready(7));
    assert_eq!(surface.0, ["cached"]);

    let skipped = AppSessionRuntime::stage_resume_view(LoadOutcome::Older(view), 24, 80, &mut surface);
    assert_eq!(skipped.stage, ResumeViewStage::None);
    assert_eq!(surface.0.len(), 1);
}

#[test]
fn historical_session_labels_record_reflow_for_later_session_actions() {
    let mut labels = HistoricalSessionLabels::new("/workspace");
    let run = ToolCall::local(
        ToolCallId::new("call_run").expect("call id"),
        ToolName::new("shell").expect("tool name"),
        r#"{"action":"run","command":"bun run pipeline"}"#.to_owned(),
    );
    let result = PersistedToolResult::new(
        run.id.clone(),
        run.name.clone(),
        PersistedToolStatus::Success,
        r#"{"session_id":"shell-4","state":"running"}"#,
    );
    labels.record(&run, &result);

    let observe = ToolCall::local(
        ToolCallId::new("call_observe").expect("call id"),
        ToolName::new("shell").expect("tool name"),
        r#"{"action":"interact","session_id":"shell-4"}"#.to_owned(),
    );
    assert_eq!(labels.reflow_for_call(&observe), Some("bun run pipeline"));
    assert_eq!(labels.compact_for_call(&observe), Some("bun run pipeline"));
}

#[test]
fn historical_session_id_falls_back_to_a_bounded_scan_when_json_is_truncated() {
    assert_eq!(
        historical_session_id_from_output(r#"{"session_id":"shell-9","state":""#).as_deref(),
        Some("shell-9")
    );
    assert_eq!(historical_session_id_from_output("not json"), None);
}
