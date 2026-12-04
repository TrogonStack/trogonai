use std::future::Future;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use trogonai_harness_host::memory::{FixedTimer, MemoryFileSystem};
use trogonai_harness_host::{MapEnvironment, NoEnvironment};

use super::*;

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = Box::pin(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
fn activity_selector_matches_normal_frame_activity() {
    assert!(activity_matches(None, ObservedActivity::None));
    assert!(activity_matches(Some(ActivityKind::None), ObservedActivity::None));
    assert!(activity_matches(
        Some(ActivityKind::TurnThinking),
        ObservedActivity::TurnThinking { label: "thinking" }
    ));
    assert!(activity_matches(
        Some(ActivityKind::ToolSlot),
        ObservedActivity::ToolSlot {
            entry_id: 1,
            active: true,
            tool_kind: ToolActivityKind::Command,
            fallback_label: "Running sleep 5",
            thinking_label: None,
        }
    ));
    assert!(!activity_matches(
        Some(ActivityKind::TurnThinking),
        ObservedActivity::ToolSlot {
            entry_id: 1,
            active: true,
            tool_kind: ToolActivityKind::Command,
            fallback_label: "Running sleep 5",
            thinking_label: None,
        }
    ));
}

#[test]
fn alternate_screen_selection_writes_sidecars_and_records_marker() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/observe/arm",
            "kind=alternate_screen\nscenario=approval\ncheckpoint=visible\nsequence_floor=0\n",
        )
        .with_file("/observe/release", "");
    let environment = MapEnvironment::new().with(OBSERVE_DIR_VARIABLE, "/observe");
    let timer = FixedTimer::default();
    let markers = Mutex::new(Vec::new());
    let record_marker = |marker: &str| {
        markers.lock().expect("markers poisoned").push(marker.to_owned());
    };
    let context = UiObserverContext {
        environment: &environment,
        files: &files,
        timer: &timer,
        tracer: None,
        record_marker: &record_marker,
    };
    let mut observer = UiObserver::default();
    block_on(observer.observe_alternate_screen(
        &context,
        AlternateScreenInput {
            request_id: 7,
            rows: 24,
            cols: 80,
            file_identity_visible: true,
            all_decision_controls_visible: true,
            changed_or_notice_visible: false,
            document_scrollable: true,
        },
    ));

    assert_eq!(
        block_on(files.read_to_string(Path::new("/observe/frames.jsonl"))).expect("frames record"),
        "{\"sequence\":1,\"kind\":\"alternate_screen\",\"request_id\":7,\"rows\":24,\"cols\":80,\"file_identity_visible\":true,\"all_decision_controls_visible\":true,\"changed_or_notice_visible\":false,\"document_scrollable\":true}\n"
    );
    assert_eq!(
        block_on(files.read_to_string(Path::new("/observe/checkpoint.json"))).expect("checkpoint"),
        "{\"scenario\":\"approval\",\"checkpoint\":\"visible\",\"sequence\":1,\"kind\":\"alternate_screen\"}\n"
    );
    assert_eq!(
        markers.lock().expect("markers poisoned").as_slice(),
        ["ui-observer:approval:visible:frame:1"]
    );
}

#[test]
fn relative_observe_directory_disables_without_touching_files() {
    let files = MemoryFileSystem::new();
    let environment = MapEnvironment::new().with(OBSERVE_DIR_VARIABLE, "relative");
    let timer = FixedTimer::default();
    let context = UiObserverContext {
        environment: &environment,
        files: &files,
        timer: &timer,
        tracer: None,
        record_marker: &|_| {},
    };
    let mut observer = UiObserver::default();
    assert!(!block_on(observer.enabled(&context)));
    assert!(!block_on(files.exists(Path::new("relative/frames.jsonl"))));
}

#[test]
fn absent_environment_variable_leaves_observer_disabled() {
    let files = MemoryFileSystem::new();
    let timer = FixedTimer::default();
    let context = UiObserverContext {
        environment: &NoEnvironment,
        files: &files,
        timer: &timer,
        tracer: None,
        record_marker: &|_| {},
    };
    assert!(!block_on(UiObserver::default().enabled(&context)));
}
