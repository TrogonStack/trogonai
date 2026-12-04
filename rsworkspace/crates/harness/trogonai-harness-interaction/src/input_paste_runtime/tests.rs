use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::trace::CapturingTraceSink;
use trogonai_harness_images::SnapshotFailureError;
use trogonai_harness_types::UnixMillis;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoticeFailure;

impl Display for NoticeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("notice failure")
    }
}

#[derive(Default)]
struct Sink {
    resets: usize,
    renders: Vec<InputLimitSurface>,
    notices: Vec<SemanticNotice>,
}

impl InputLimitFeedbackSink for Sink {
    type Error = NoticeFailure;

    fn request_render(&mut self, surface: InputLimitSurface) {
        self.renders.push(surface);
    }

    fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.push(notice);
        Ok(())
    }
}

impl PasteRuntimeSink for Sink {
    fn reset_escape_decoder(&mut self) {
        self.resets += 1;
    }
}

struct Admission;

#[async_trait]
impl ImageAdmission for Admission {
    async fn capture_image_attachment(
        &self,
        _attachment: &mut ImageAttachment,
        _source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        Ok(())
    }

    async fn discard_image_snapshots(&self, _attachments: &mut [ImageAttachment]) {}

    async fn write_domain_notice(&self, _notice: SemanticNotice) {}
}

#[derive(Default)]
struct Field {
    text: String,
    active: bool,
}

impl PasteField for Field {
    fn insert_paste(&mut self, text: &str, ceiling: usize) -> InsertOutcome {
        if !self.active {
            return InsertOutcome::Inactive;
        }
        if self.text.len().saturating_add(text.len()) > ceiling {
            return InsertOutcome::LimitExceeded;
        }
        self.text.push_str(text);
        InsertOutcome::Inserted
    }
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/work").expect("an absolute root")
}

fn delivery<'a>(
    runtime: &'a mut Runtime,
    tracer: &'a Tracer,
    sink: &'a mut Sink,
    images: ImagePasteContext<'a>,
) -> PasteDelivery<'a, Sink> {
    PasteDelivery {
        runtime,
        tracer,
        sink,
        question: None,
        approval: None,
        images,
        skills: None,
    }
}

#[test]
fn approval_amendment_paste_normalizes_line_and_tab_separators_to_spaces() {
    let mut bytes = b"one\r\ntwo\rthree\n\tfour".to_vec();
    normalize_line_endings_in_place(&mut bytes);
    normalize_approval_amendment_paste_in_place(&mut bytes);
    assert_eq!(bytes, b"one two three  four");
}

#[test]
fn question_prompt_takes_precedence_over_an_approval_amendment() {
    assert_eq!(PasteFocus::resolve(true, false, true, true), PasteFocus::DecisionPrompt);
    assert_eq!(
        PasteFocus::resolve(true, true, true, true),
        PasteFocus::QuestionFreeform
    );
}

#[test]
fn paste_start_drops_pending_gesture_arms_before_capture() {
    let trace_sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(trace_sink.clone());
    let mut runtime = Runtime::new();
    runtime.gestures_mut().press_ctrl_c_exit(UnixMillis::new(10));
    runtime.gestures_mut().press_escape_clear(UnixMillis::new(10));
    runtime.gestures_mut().press_escape_interrupt(UnixMillis::new(10));
    let mut sink = Sink::default();

    begin_paste(&mut runtime, &tracer, &mut sink, PasteFocus::Composer, 4096);

    assert!(!runtime.gestures().is_ctrl_c_exit_armed());
    assert!(!runtime.gestures().is_escape_clear_armed());
    assert!(!runtime.gestures().is_escape_interrupt_armed());
    assert_eq!(sink.resets, 1);
    assert_eq!(sink.renders, [InputLimitSurface::Footer]);
    assert!(
        trace_sink
            .written()
            .contains("event=esc_interrupt_disarmed reason=pending_gesture_reset")
    );
}

#[test]
fn a_question_freeform_receives_one_normalized_paste() {
    let tracer = Tracer::disabled();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let mut sink = Sink::default();
    begin_paste(&mut runtime, &tracer, &mut sink, PasteFocus::QuestionFreeform, 4096);
    for byte in b"one\r\ntwo\x1b[201~" {
        handle_active_paste_byte(&mut runtime, *byte);
    }
    let mut field = Field {
        active: true,
        ..Field::default()
    };
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );
    delivery.question = Some(&mut field);

    assert!(block_on(settle_paste_delivery_epoch(&mut delivery, 4096)).expect("the field accepts the paste"));

    assert_eq!(field.text, "one\ntwo");
    assert!(!runtime.paste().is_active());
    assert!(sink.renders.contains(&InputLimitSurface::Modal));
}

const SUFFIX_NOTICE: &str = "Input that arrived right after the paste was ignored.";

#[test]
fn a_same_read_suffix_keeps_the_paste_and_says_the_suffix_was_ignored() {
    let trace_sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(trace_sink.clone());
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let mut sink = Sink::default();
    begin_paste(&mut runtime, &tracer, &mut sink, PasteFocus::Composer, 4096);
    for byte in b"safe\x1b[201~\r" {
        handle_active_paste_byte(&mut runtime, *byte);
    }
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    assert!(block_on(settle_paste_delivery_epoch(&mut delivery, 4096)).expect("the notice is recorded"));

    assert_eq!(runtime.editor().composer().text(), "safe");
    assert_eq!(sink.notices.len(), 1);
    assert_eq!(sink.notices[0].body, SUFFIX_NOTICE);
    assert_eq!(sink.notices[0].tone, NoticeTone::Warning);
    assert!(
        trace_sink
            .written()
            .contains("paste suffix dropped owner=composer bytes=1 reason=same_delivery_as_end_marker")
    );
}

#[test]
fn a_paste_with_nothing_after_it_says_nothing() {
    let tracer = Tracer::disabled();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let mut sink = Sink::default();
    begin_paste(&mut runtime, &tracer, &mut sink, PasteFocus::Composer, 4096);
    for byte in b"safe\x1b[201~" {
        handle_active_paste_byte(&mut runtime, *byte);
    }
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    assert!(block_on(settle_paste_delivery_epoch(&mut delivery, 4096)).expect("it settles"));

    assert_eq!(runtime.editor().composer().text(), "safe");
    assert!(sink.notices.is_empty());
}

fn settle_a_modal_paste_with_a_suffix(focus: PasteFocus) -> (String, Sink) {
    let tracer = Tracer::disabled();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let mut sink = Sink::default();
    begin_paste(&mut runtime, &tracer, &mut sink, focus, 4096);
    for byte in b"new\x1b[201~\r" {
        handle_active_paste_byte(&mut runtime, *byte);
    }
    let mut field = Field {
        text: "keep".to_owned(),
        active: true,
    };
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );
    match focus {
        PasteFocus::ApprovalAmendment => delivery.approval = Some(&mut field),
        _ => delivery.question = Some(&mut field),
    }
    assert!(block_on(settle_paste_delivery_epoch(&mut delivery, 4096)).expect("it settles"));
    assert!(!runtime.paste().is_active());
    (field.text, sink)
}

#[test]
fn an_approval_amendment_keeps_its_paste_and_never_runs_the_suffix() {
    let (text, sink) = settle_a_modal_paste_with_a_suffix(PasteFocus::ApprovalAmendment);

    assert_eq!(text, "keepnew");
    assert_eq!(sink.notices.len(), 1);
    assert_eq!(sink.notices[0].body, SUFFIX_NOTICE);
}

#[test]
fn a_question_freeform_keeps_its_paste_and_never_runs_the_suffix() {
    let (text, sink) = settle_a_modal_paste_with_a_suffix(PasteFocus::QuestionFreeform);

    assert_eq!(text, "keepnew");
    assert_eq!(sink.notices.len(), 1);
    assert_eq!(sink.notices[0].body, SUFFIX_NOTICE);
}

#[test]
fn an_invalid_utf8_paste_is_rejected_without_changing_the_draft() {
    let tracer = Tracer::disabled();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    runtime.editor_mut().composer_mut().set_text("draft");
    let mut sink = Sink::default();
    begin_paste(&mut runtime, &tracer, &mut sink, PasteFocus::Composer, 4096);
    for byte in [0xff].iter().chain(b"\x1b[201~") {
        handle_active_paste_byte(&mut runtime, *byte);
    }
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    assert!(block_on(settle_paste_delivery_epoch(&mut delivery, 4096)).expect("the invalid text notice is recorded"));

    assert_eq!(runtime.editor().composer().text(), "draft");
    assert_eq!(
        sink.notices.last().map(|notice| notice.body.as_str()),
        Some("Pasted text contains unsupported bytes and was not added to the draft.")
    );
}

#[test]
fn an_overflowing_paste_reports_the_attempted_size_and_changes_nothing() {
    let tracer = Tracer::disabled();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let mut sink = Sink::default();
    begin_paste(&mut runtime, &tracer, &mut sink, PasteFocus::Composer, 2);
    for byte in b"abc\x1b[201~" {
        handle_active_paste_byte(&mut runtime, *byte);
    }
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    assert!(block_on(settle_paste_delivery_epoch(&mut delivery, 2)).expect("the input limit notice is recorded"));

    assert!(runtime.editor().composer().text().is_empty());
    assert_eq!(
        sink.notices.last().map(|notice| notice.body.as_str()),
        Some("That edit exceeds the local prompt safety limit and was not applied.")
    );
}

#[test]
fn a_small_paste_replaces_a_selection_within_the_existing_budget() {
    let tracer = Tracer::disabled();
    let files = MemoryFileSystem::new();
    let reader = ImageReader::new(Arc::new(files));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    runtime.editor_mut().composer_mut().set_text("abcde");
    assert!(runtime.editor_mut().composer_mut().begin_selection(1));
    assert!(runtime.editor_mut().composer_mut().extend_selection(4));
    runtime.paste_mut().captured_mut().extend_from_slice(b"XYZ");
    let mut sink = Sink::default();
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    block_on(finalize_pasted_block(&mut delivery, 5)).expect("the paste fits");

    assert_eq!(runtime.editor().composer().text(), "aXYZe");
    assert!(runtime.editor().composer().selection().is_none());
    assert!(runtime.editor_mut().undo(&tracer));
    assert_eq!(runtime.editor().composer().text(), "abcde");
}

#[test]
fn a_large_paste_is_registered_behind_one_placeholder() {
    let tracer = Tracer::disabled();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let large = "x".repeat(trogonai_harness_input::LARGE_PASTE_CHARACTER_THRESHOLD + 1);
    runtime.paste_mut().captured_mut().extend_from_slice(large.as_bytes());
    let mut sink = Sink::default();
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    block_on(finalize_pasted_block(&mut delivery, large.len())).expect("the backing fits");

    assert_eq!(runtime.editor().composer().text(), "[Pasted text #1, 1 line]");
    assert_eq!(runtime.editor().entities().pastes().blocks()[0].text(), large);
    assert_eq!(runtime.editor().entities().next_paste_id(), PasteId::new(2));
}

#[test]
fn image_path_paste_preserves_spacing_and_registers_attachments_in_order() {
    let tracer = Tracer::disabled();
    let files = MemoryFileSystem::new()
        .with_bytes("/work/a.png", b"\x89PNG\r\n\x1a\n".to_vec())
        .with_bytes("/work/b.png", b"\x89PNG\r\n\x1a\n".to_vec());
    let reader = ImageReader::new(Arc::new(files));
    let workspace_root = root();
    let admission = Admission;
    let mut runtime = Runtime::new();
    let mut sink = Sink::default();
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::default();
    let mut delivery = delivery(
        &mut runtime,
        &tracer,
        &mut sink,
        ImagePasteContext {
            reader: &reader,
            workspace_root: &workspace_root,
            admission: &admission,
            pending_images: &mut pending,
            image_ids: &mut ids,
        },
    );

    block_on(handle_pasted_bytes(
        &mut delivery,
        "before  a.png\tmiddle b.png, after",
        4096,
    ))
    .expect("both images are admitted");

    assert_eq!(
        runtime.editor().composer().text(),
        "before  [Image #1]\tmiddle [Image #2], after"
    );
    assert_eq!(pending.iter().map(|image| image.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(runtime.editor().entities().images().len(), 2);
    assert_eq!(ids.peek(), Some(3));
}
