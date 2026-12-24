use super::*;
use trogonai_harness_host::terminal_output::CapturingTerminalOutput;

fn transcript_with_replies(replies: &[&str]) -> TranscriptRuntime {
    let mut transcript = TranscriptRuntime {
        layout: Layout::from_size(24, 80, crate::app::FOOTER_ROWS).expect("layout"),
        ..TranscriptRuntime::default()
    };
    for reply in replies {
        let _ = transcript.write_transcript(format!("{reply}\n").as_bytes(), true);
    }
    transcript
}

#[test]
fn opening_paints_the_transcript_on_the_alternate_screen_once_until_it_changes() {
    let output = CapturingTerminalOutput::new();
    let mut transcript = transcript_with_replies(&["FIRST_REPLY", "SECOND_REPLY"]);
    let mut metrics = Metrics::default();
    let mut surface = FullTranscriptSurface::default();

    surface.open(&output, &mut transcript, &mut metrics).expect("opens");
    assert!(surface.is_open());
    assert!(transcript.full_transcript_active());
    assert!(surface.paint(&output, &mut transcript, &mut metrics).expect("paints"));
    let first = output.written();
    let text = String::from_utf8_lossy(&first);
    assert!(text.starts_with("\x1b[?1049h"), "{text:?}");
    assert!(
        text.contains("FIRST_REPLY") && text.contains("SECOND_REPLY"),
        "{text:?}"
    );

    assert!(surface.paint(&output, &mut transcript, &mut metrics).expect("paints"));
    assert_eq!(output.written(), first, "an unchanged screen is not painted again");

    let _ = transcript.write_transcript(b"THIRD_REPLY\n", true);
    assert!(surface.paint(&output, &mut transcript, &mut metrics).expect("paints"));
    assert!(String::from_utf8_lossy(&output.written()[first.len()..]).contains("THIRD_REPLY"));
}

#[test]
fn closing_leaves_the_alternate_screen_and_stops_painting_over_the_inline_frame() {
    let output = CapturingTerminalOutput::new();
    let mut transcript = transcript_with_replies(&["ONLY_REPLY"]);
    let mut metrics = Metrics::default();
    let mut surface = FullTranscriptSurface::default();
    surface.open(&output, &mut transcript, &mut metrics).expect("opens");

    surface.close(&output, &mut transcript, &mut metrics).expect("closes");
    assert!(!surface.is_open());
    assert!(!transcript.full_transcript_active());
    assert!(String::from_utf8_lossy(&output.written()).ends_with("\x1b[?1049l"));
    let closed = output.written();
    assert!(!surface.paint(&output, &mut transcript, &mut metrics).expect("paints"));
    assert_eq!(output.written(), closed);
}
