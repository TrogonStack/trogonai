use trogonai_harness_host::Tracer;
use trogonai_harness_permissions::approval_prompt::ApprovalPrompt;
use trogonai_harness_text::width::visible_width_ignoring_ansi;

use super::*;

fn test_layout(rows: u16, cols: u16) -> Layout {
    Layout::from_geometry(rows, cols, 1, 1, 1, 1, 1)
}

/// Drops SGR sequences so assertions about drawn characters are not fooled
/// by the digits inside escape codes such as the `0` in a reset.
fn visible_text(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let mut visible = String::new();
    let mut rest = raw.as_str();
    while let Some(escape) = rest.find('\x1b') {
        visible.push_str(&rest[..escape]);
        rest = match rest[escape..].find('m') {
            Some(end) => &rest[escape + end + 1..],
            None => "",
        };
    }
    visible.push_str(rest);
    visible
}

fn with_projection<R>(
    request: PermissionRequest,
    review: Option<&FileReview<'_>>,
    f: impl FnOnce(ApprovalProjection<'_, '_>) -> R,
) -> R {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(request)));
    // sync_review reports whether the held review changed, so attaching
    // nothing to a command request is a truthful false rather than a failure.
    prompt.sync_review(review);
    f(prompt.projection().expect("a projection"))
}

#[test]
fn short_commands_remain_inline() {
    let command = PermissionRequest::new(1, "shell.run printf short")
        .expect("a request")
        .about_a_command("printf short");
    assert!(!needs_screen(&command, test_layout(24, 80), 0));
}

#[test]
fn command_layout_preserves_hard_newlines_and_word_boundaries() {
    let request = PermissionRequest::new(1, "shell.run cat")
        .expect("a request")
        .about_a_command("cat <<'EOF'\nline one\nEOF");
    with_projection(request, None, |approval| {
        let mut state = ApprovalScreenState::default();
        let painted = paint(
            &RenderTheme::default(),
            PaintInput {
                approval,
                screen_state: &mut state,
                entries: &[],
                transcript_styles: Styles::default(),
                layout: test_layout(16, 80),
                clear_display: true,
            },
        )
        .expect("paint");
        let text = String::from_utf8_lossy(&painted.bytes);
        assert!(text.contains("  $ cat <<'EOF'"));
        assert!(text.contains("    line one"));
        assert!(text.contains("    EOF"));
    });
}

#[test]
fn the_full_screen_shows_what_the_repository_makes_git_run_under_the_command() {
    let programs: Vec<String> = (0..30).map(|index| format!("hook hook-{index:02}")).collect();
    let request = PermissionRequest::new(1, "shell.run git fetch origin")
        .expect("a request")
        .about_a_command("git fetch origin")
        .showing_repository_git_programs(programs, false);
    assert!(
        needs_screen(&request, test_layout(24, 80), 0),
        "thirty programs do not fit beside the inline question"
    );
    with_projection(request, None, |approval| {
        let mut state = ApprovalScreenState::default();
        let painted = paint(
            &RenderTheme::default(),
            PaintInput {
                approval,
                screen_state: &mut state,
                entries: &[],
                transcript_styles: Styles::default(),
                layout: test_layout(60, 80),
                clear_display: true,
            },
        )
        .expect("paint");
        let text = visible_text(&painted.bytes);
        assert!(text.contains("  $ git fetch origin"));
        assert!(text.contains("    git config in this repository also runs:"));
        assert!(text.contains("      hook hook-00"));
        assert!(text.contains("      hook hook-29"));
    });
}

#[test]
fn spaced_file_chrome_separates_header_question_and_choices() {
    assert_eq!(
        file_screen_layout(FILE_SCREEN_SPACED_CONTROLS_MIN_ROWS).chrome_rows,
        &SPACED_FILE_APPROVAL_CHROME_ROWS
    );
}

#[test]
fn transcript_layout_keeps_sparse_checkpoints_for_large_histories() {
    let transcript = "history row\n".repeat(50_000);
    let document = TranscriptDocumentLayout::new(transcript.as_bytes(), 80);
    assert_eq!(50_000, document.total_rows);
    assert!(document.checkpoints.len() < 1_000);
}

#[test]
fn full_review_wraps_without_omitting_changed_bytes() {
    let review = FileReview::new(b"", b"abcdefgh\n").expect("a review");
    let rows = walk_review_rows(FileReviewSource::Full(&review), 12).expect("rows");
    let joined = rows.iter().map(|row| row.segment.as_str()).collect::<String>();
    assert!(joined.contains("ab"));
    assert!(joined.contains("gh"));
}

#[test]
fn exact_unchanged_line_elisions_are_not_numbered() {
    let before = b"lead-01\nlead-02\nlead-03\nlead-04\nlead-05\nlead-06\nlead-07\nlead-08\nold\ntail-01\ntail-02\ntail-03\ntail-04\ntail-05\ntail-06\ntail-07\ntail-08\n";
    let after = b"lead-01\nlead-02\nlead-03\nlead-04\nlead-05\nlead-06\nlead-07\nlead-08\nnew\ntail-01\ntail-02\ntail-03\ntail-04\ntail-05\ntail-06\ntail-07\ntail-08\n";
    let review = FileReview::new(before, after).expect("a review");
    let rows = walk_review_rows(FileReviewSource::Full(&review), 80).expect("rows");
    let elision = rows
        .iter()
        .find(|row| row.line.op == PreviewOp::Elision)
        .expect("an elision");
    let mut prefix = Vec::new();
    append_review_prefix(&mut prefix, &RenderTheme::default(), &elision.line, true);
    assert!(!visible_text(&prefix).chars().any(|c| c.is_ascii_digit()));
    assert_eq!("3 unchanged lines ⋯", elision.segment);
}

#[test]
fn command_hint_keeps_enter_and_esc_guidance_at_narrow_widths() {
    let theme = RenderTheme::default();
    let mut wide = Vec::new();
    write_command_review_hint(&mut wide, &theme, 5, 100, true);
    let wide = String::from_utf8_lossy(&wide);
    assert!(wide.contains("wheel scroll"));
    assert!(wide.contains("tab amend"));
    assert!(wide.contains("esc cancel"));

    let mut navigation = Vec::new();
    write_command_review_hint(&mut navigation, &theme, 5, 100, false);
    let navigation = String::from_utf8_lossy(&navigation);
    assert!(navigation.contains("tab options"));
    assert!(!navigation.contains("tab amend"));

    let mut narrow = Vec::new();
    write_command_review_hint(&mut narrow, &theme, 5, 60, true);
    let narrow = String::from_utf8_lossy(&narrow);
    assert!(narrow.contains("wheel scroll"));
    assert!(narrow.contains("enter confirm"));
    assert!(narrow.contains("esc cancel"));
    assert!(!narrow.contains("Options"));
    assert!(visible_width_ignoring_ansi(&narrow) <= 60);

    let mut minimal = Vec::new();
    write_command_review_hint(&mut minimal, &theme, 5, 40, true);
    let minimal = String::from_utf8_lossy(&minimal);
    assert!(minimal.contains("enter confirm"));
    assert!(minimal.contains("esc cancel"));
    assert!(!minimal.contains("wheel scroll"));
    assert!(visible_width_ignoring_ansi(&minimal) <= 40);
}

#[test]
fn wheel_direction_moves_three_document_rows() {
    assert_eq!(3, document_wheel_delta(MouseWheel::Up));
    assert_eq!(-3, document_wheel_delta(MouseWheel::Down));
}
