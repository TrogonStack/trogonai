use std::sync::Arc;

use trogonai_harness_host::trace::CapturingTraceSink;

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NoticeFailure;

#[derive(Default)]
struct Sink {
    renders: Vec<InputLimitSurface>,
    notices: Vec<SemanticNotice>,
    fail_notice: bool,
}

impl InputLimitFeedbackSink for Sink {
    type Error = NoticeFailure;

    fn request_render(&mut self, surface: InputLimitSurface) {
        self.renders.push(surface);
    }

    fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error> {
        if self.fail_notice {
            return Err(NoticeFailure);
        }
        self.notices.push(notice);
        Ok(())
    }
}

fn tracing() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    (Tracer::disabled().with_sink(sink.clone()), sink)
}

#[test]
fn a_composer_rejection_requests_the_footer_and_the_prompt_safety_notice() {
    let (tracer, trace) = tracing();
    let mut rejection = RejectionNotice::new();
    let mut sink = Sink::default();

    report(&tracer, &mut rejection, &mut sink, Owner::Composer, 4097).expect("the notice is recorded");

    assert_eq!(sink.renders, [InputLimitSurface::Footer]);
    assert_eq!(sink.notices.len(), 1);
    assert_eq!(sink.notices[0].topic, "input");
    assert_eq!(sink.notices[0].tone, NoticeTone::Error);
    assert_eq!(
        sink.notices[0].body,
        "That edit exceeds the local prompt safety limit and was not applied."
    );
    assert!(trace.written().contains(
        "[input] edit rejected owner=composer bytes=4097 \
             boundary=prompt_resource reason=input_limit"
    ));
}

#[test]
fn repeated_rejections_are_traced_but_presented_once_per_owner() {
    let (tracer, trace) = tracing();
    let mut rejection = RejectionNotice::new();
    let mut sink = Sink::default();

    report(&tracer, &mut rejection, &mut sink, Owner::Composer, 1).expect("first");
    report(&tracer, &mut rejection, &mut sink, Owner::Composer, 2).expect("repeat");
    report(&tracer, &mut rejection, &mut sink, Owner::QuestionFreeform, 3).expect("different owner");

    assert_eq!(sink.renders, [InputLimitSurface::Footer, InputLimitSurface::Modal]);
    assert_eq!(sink.notices.len(), 2);
    assert_eq!(trace.written().matches("reason=input_limit").count(), 3);
    assert!(
        trace
            .written()
            .contains("owner=question_freeform bytes=3 boundary=decision_input")
    );
    assert_eq!(
        sink.notices[1].body,
        "That edit exceeds the input limit and was not applied."
    );
}

#[test]
fn a_failed_notice_clears_the_episode_for_a_retry() {
    let tracer = Tracer::disabled();
    let mut rejection = RejectionNotice::new();
    let mut sink = Sink {
        fail_notice: true,
        ..Sink::default()
    };

    assert_eq!(
        report(&tracer, &mut rejection, &mut sink, Owner::ApprovalAmendment, 5,),
        Err(NoticeFailure)
    );
    assert_eq!(rejection.owner(), None);

    sink.fail_notice = false;
    report(&tracer, &mut rejection, &mut sink, Owner::ApprovalAmendment, 5).expect("retry");
    assert_eq!(sink.renders, [InputLimitSurface::Modal, InputLimitSurface::Modal]);
    assert_eq!(sink.notices.len(), 1);
}
