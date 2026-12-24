use trogonai_harness_host::Tracer;
use trogonai_harness_permissions::approval_prompt::ApprovalPrompt;
use trogonai_harness_permissions::{Action, AmendmentPolicy};
use trogonai_harness_text::{PreviewPath, PreviewSummary};

use super::*;

fn preview(lines: Vec<PreviewRow<String>>) -> FileChangePreview<String> {
    let additions = lines.iter().filter(|line| line.op() == PreviewOp::Addition).count();
    let deletions = lines.iter().filter(|line| line.op() == PreviewOp::Deletion).count();
    FileChangePreview::new(
        PreviewPath::new("src/note.txt".to_owned(), 4, false).expect("path"),
        lines,
        PreviewSummary {
            additions,
            deletions,
            truncated: false,
        },
    )
    .expect("preview")
}

fn file_request(lines: Vec<PreviewRow<String>>) -> FileApprovalRequest {
    FileApprovalRequest::new(
        MutationOperation::Edit,
        FileApprovalIntent::Mutation,
        preview(lines),
        FileApprovalScope::WorkspaceFiles,
    )
}

fn with_projection<R>(request: PermissionRequest, test: impl for<'a> FnOnce(ApprovalProjection<'a, 'a>) -> R) -> R {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(&tracer, Some(request)));
    test(prompt.projection().expect("projection"))
}

#[test]
fn full_file_frame_is_affirmative_and_uses_every_desired_row() {
    let request = file_request(vec![
        PreviewRow::Deletion {
            old_line: Some(2),
            text: "before".to_owned(),
        },
        PreviewRow::Addition {
            new_line: Some(2),
            text: "after".to_owned(),
        },
    ]);
    let projection = project_file_approval(&request, 0, 96, file_approval_desired_rows(request.preview()));
    assert!(projection.affirmative_eligible());
    assert_eq!(
        projection.rows().len(),
        usize::from(file_approval_desired_rows(request.preview()))
    );
}

#[test]
fn constrained_height_discloses_hidden_preview_before_affirming() {
    let mut lines = Vec::new();
    for number in 1..=3 {
        lines.push(PreviewRow::Deletion {
            old_line: Some(number),
            text: format!("old {number}"),
        });
        lines.push(PreviewRow::Addition {
            new_line: Some(number),
            text: format!("new {number}"),
        });
    }
    let projection = project_file_approval(&file_request(lines), 0, 96, 8);
    assert!(projection.affirmative_eligible());
    assert!(projection.hidden_preview_count > 0);
    assert!(projection.hidden_preview_disclosed);
}

#[test]
fn narrow_file_rows_never_exceed_the_requested_width() {
    let request = file_request(vec![PreviewRow::Addition {
        new_line: Some(1),
        text: "new".to_owned(),
    }]);
    let theme = RenderTheme::default();
    for width in [1, 7, 32, 96] {
        let projection = project_file_approval(&request, 0, width, 8);
        for kind in projection.rows() {
            let row = compose_file_approval_row(&theme, &request, &projection, 0, None, width, *kind);
            assert!(visible_width_ignoring_ansi(&row) <= usize::from(width));
        }
    }
}

#[test]
fn command_projection_keeps_newlines_but_encodes_other_controls() {
    assert_eq!(
        project_command_text("printf '\\x0a'\nprintf '\x1b[31m'\r").as_str(),
        "printf '\\x0a'\nprintf '\\x1b[31m'\\x0d"
    );
}

#[test]
fn command_segments_retain_empty_hard_lines() {
    let mut segments = CommandSegmentIterator::with_content_width("one\n\nthree\n", 80);
    assert_eq!(segments.next_segment(), Ok(Some("one")));
    assert_eq!(segments.next_segment(), Ok(Some("")));
    assert_eq!(segments.next_segment(), Ok(Some("three")));
    assert_eq!(segments.next_segment(), Ok(Some("")));
    assert_eq!(segments.next_segment(), Ok(None));
}

#[test]
fn command_segments_wrap_at_word_boundaries() {
    let command = "curl --header alpha --header bravo";
    assert_eq!(inline_command_segment(command, 28, 0), Ok(Some("curl --header alpha")));
    assert_eq!(inline_command_segment(command, 28, 1), Ok(Some("--header bravo")));
    assert_eq!(inline_command_segment(command, 28, 2), Ok(None));
}

#[test]
fn annotation_is_removed_from_action_but_retained_as_reason() {
    let label = "shell.run git reset --hard (risk: command may discard version-control state)";
    assert_eq!(command_target(label), Some("git reset --hard"));
    assert_eq!(
        approval_annotation(approval_target(label)),
        Some("command may discard version-control state")
    );
}

#[test]
fn explicit_explanation_precedes_annotation_reason() {
    let theme = RenderTheme::default();
    let reason = approval_reason_line(
        &theme,
        "shell.run git reset --hard (risk: destructive)",
        "git reset --hard (risk: destructive)",
        Some("deterministic explanation"),
        false,
    );
    assert!(reason.contains("deterministic explanation"));
    assert!(!reason.contains("Reason:"));
}

#[test]
fn ordinary_commands_keep_the_reason_row_blank() {
    assert_eq!(
        approval_reason_line(
            &RenderTheme::default(),
            "shell.run cargo test",
            "cargo test",
            None,
            false,
        ),
        ""
    );
}

#[test]
fn url_reason_extracts_the_first_host() {
    assert_eq!(
        first_url_host("curl -I https://example.com:443/path"),
        Some("example.com")
    );
}

#[test]
fn amendment_window_tracks_cursor_by_display_units() {
    let exact = approval_draft_window("abc", 1, 3);
    assert_eq!(exact.before, "a");
    assert_eq!(exact.cursor_unit, "b");
    assert_eq!(exact.after, "c");

    let unicode = approval_draft_window("ab漢cd", 2, 3);
    assert_eq!(unicode.before, "b");
    assert_eq!(unicode.cursor_unit, "漢");
    assert_eq!(unicode.after, "");

    assert!(!approval_draft_window("abc", 1, 0).cursor_visible);
}

#[test]
fn subagent_header_identifies_the_requester_and_command_kind() {
    let theme = RenderTheme::default();
    let request = PermissionRequest::new(1, "shell.run touch marker")
        .expect("request")
        .from_subagent("approval-child")
        .expect("origin");
    with_projection(request, |approval| {
        let row = compose_approval_panel_row(&theme, approval, 120, 0, APPROVAL_PANEL_ROWS_SPACIOUS);
        assert!(row.contains("Subagent approval-child needs permission"));
        assert!(row.contains("Command"));
    });
}

#[test]
fn file_hint_keeps_wheel_and_cancel_guidance_at_eighty_columns() {
    let request = file_request(vec![PreviewRow::Addition {
        new_line: Some(1),
        text: "new".to_owned(),
    }]);
    let row = compose_file_approval_screen_row(
        &RenderTheme::default(),
        &request,
        FileApprovalScreenRowKind::Hint,
        FileApprovalScreenRowInput {
            origin: &RequestOrigin::ActiveSession,
            selected_choice: 0,
            width: 80,
            affirmative_visible: true,
            document_scrollable: true,
            amendment: None,
        },
    );
    assert!(row.text.contains("wheel scroll"));
    assert!(row.text.contains("esc cancel"));
    assert!(visible_width_ignoring_ansi(&row.text) <= 80);
}

#[test]
fn a_file_confirmation_renders_only_the_two_answers_it_accepts() {
    let file = file_request(vec![PreviewRow::Addition {
        new_line: Some(1),
        text: "new".into(),
    }]);
    let request = PermissionRequest::new(1, "write_file")
        .unwrap()
        .about_a_file(file.clone())
        .unwrap()
        .without_amendment()
        .confirming_only();
    with_projection(request, |approval| {
        let theme = RenderTheme::default();
        let input = FileApprovalScreenRowInput {
            origin: approval.request().origin(),
            selected_choice: 0,
            width: 100,
            affirmative_visible: true,
            document_scrollable: false,
            amendment: Some(approval),
        };
        let once = compose_file_approval_screen_row(&theme, &file, FileApprovalScreenRowKind::Choice(0), input);
        let deny = compose_file_approval_screen_row(&theme, &file, FileApprovalScreenRowKind::Choice(1), input);
        let absent = compose_file_approval_screen_row(&theme, &file, FileApprovalScreenRowKind::Choice(2), input);
        let hint = compose_file_approval_screen_row(&theme, &file, FileApprovalScreenRowKind::Hint, input);
        assert!(once.text.contains("Apply once"));
        assert!(deny.text.contains("Don't apply"));
        assert!(!deny.text.contains("allow workspace"));
        assert!(absent.text.is_empty());
        assert!(hint.text.contains("1–2"));
        let projection = project_file_approval_with_answers(&file, 0, 100, 20, approval.decision().offered());
        assert_eq!(
            projection
                .rows()
                .iter()
                .filter(|row| matches!(row, FileApprovalRowKind::Choice(_)))
                .count(),
            2
        );
        assert!(projection.affirmative_eligible());
    });
}

#[test]
fn complete_command_takes_precedence_over_bounded_label() {
    let label = "shell.run printf clipped...";
    let command = "printf complete-command";
    assert_eq!(command_target_for_approval(label, Some(command)), Some(command));
}

#[test]
fn equality_disclosure_uses_reveal_copy_for_external_scopes() {
    let preview = FileChangePreview::new(
        PreviewPath::new("…/external/private.txt".to_owned(), "…/external/".len(), false).expect("path"),
        vec![PreviewRow::Notice {
            text: "no content changes".to_owned(),
        }],
        PreviewSummary::default(),
    )
    .expect("preview");
    let request = FileApprovalRequest::new(
        MutationOperation::Write,
        FileApprovalIntent::EqualityDisclosure,
        preview,
        FileApprovalScope::ExternalTree("…/external".to_owned()),
    );
    let theme = RenderTheme::default();

    let header = compose_file_approval_screen_row(
        &theme,
        &request,
        FileApprovalScreenRowKind::Header,
        FileApprovalScreenRowInput {
            origin: &RequestOrigin::ActiveSession,
            selected_choice: 0,
            width: 100,
            affirmative_visible: true,
            document_scrollable: false,
            amendment: None,
        },
    );
    let allow = compose_file_approval_screen_row(
        &theme,
        &request,
        FileApprovalScreenRowKind::Choice(1),
        FileApprovalScreenRowInput {
            origin: &RequestOrigin::ActiveSession,
            selected_choice: 0,
            width: 100,
            affirmative_visible: true,
            document_scrollable: false,
            amendment: None,
        },
    );
    let deny = compose_file_approval_screen_row(
        &theme,
        &request,
        FileApprovalScreenRowKind::Choice(2),
        FileApprovalScreenRowInput {
            origin: &RequestOrigin::ActiveSession,
            selected_choice: 0,
            width: 100,
            affirmative_visible: true,
            document_scrollable: false,
            amendment: None,
        },
    );

    assert!(header.text.contains("Check"));
    assert!(allow.text.contains("Reveal + allow"));
    assert!(allow.text.contains("file changes under …/external"));
    assert!(deny.text.contains("Don't reveal"));
}

#[test]
fn file_rows_preserve_terminal_safe_basename_and_atomic_stats() {
    let path = TerminalSafe::encode("/unsafe-\x1b-wide-漢😀.txt".as_bytes(), usize::MAX).into_string();
    let preview = FileChangePreview::new(
        PreviewPath::new(path, 1, false).expect("path"),
        vec![
            PreviewRow::Addition {
                new_line: Some(1),
                text: "after".to_owned(),
            },
            PreviewRow::Deletion {
                old_line: Some(1),
                text: "before".to_owned(),
            },
        ],
        PreviewSummary {
            additions: 12,
            deletions: 345,
            truncated: true,
        },
    )
    .expect("preview");
    let request = FileApprovalRequest::new(
        MutationOperation::Edit,
        FileApprovalIntent::Mutation,
        preview,
        FileApprovalScope::WorkspaceFiles,
    );
    let header = compose_file_approval_screen_row(
        &RenderTheme::default(),
        &request,
        FileApprovalScreenRowKind::Header,
        FileApprovalScreenRowInput {
            origin: &RequestOrigin::ActiveSession,
            selected_choice: 0,
            width: 96,
            affirmative_visible: true,
            document_scrollable: false,
            amendment: None,
        },
    );
    let question = compose_file_approval_screen_row(
        &RenderTheme::default(),
        &request,
        FileApprovalScreenRowKind::Question,
        FileApprovalScreenRowInput {
            origin: &RequestOrigin::ActiveSession,
            selected_choice: 0,
            width: 96,
            affirmative_visible: true,
            document_scrollable: false,
            amendment: None,
        },
    );

    assert!(question.text.contains("\\x1b"));
    assert!(question.text.contains("漢😀.txt"));
    assert!(header.text.contains("+12"));
    assert!(header.text.contains("-345"));
    assert!(visible_width_ignoring_ansi(&header.text) <= 96);
    assert!(visible_width_ignoring_ansi(&question.text) <= 96);
}

#[test]
fn blocked_affirmative_choice_uses_statusline_style_in_both_themes() {
    let request = file_request(vec![PreviewRow::Addition {
        new_line: Some(1),
        text: "after".to_owned(),
    }]);
    for light in [false, true] {
        let theme = RenderTheme::new(light, None);
        let row = compose_file_approval_screen_row(
            &theme,
            &request,
            FileApprovalScreenRowKind::Choice(0),
            FileApprovalScreenRowInput {
                origin: &RequestOrigin::ActiveSession,
                selected_choice: 0,
                width: 96,
                affirmative_visible: false,
                document_scrollable: false,
                amendment: None,
            },
        );

        assert!(row.text.contains(theme.statusline_style.as_ref()));
        assert!(row.text.contains("! "));
        assert!(row.text.contains("resize to review"));
    }
}

#[test]
fn affirmative_projection_requires_identity_choices_and_change_evidence() {
    let request = file_request(vec![
        PreviewRow::Addition {
            new_line: Some(1),
            text: "new".to_owned(),
        },
        PreviewRow::Deletion {
            old_line: Some(2),
            text: "old".to_owned(),
        },
    ]);
    let desired_rows = file_approval_desired_rows(request.preview());

    assert!(project_file_approval(&request, 0, 96, desired_rows).affirmative_eligible());
    assert!(!project_file_approval(&request, 0, 12, desired_rows).affirmative_eligible());
    assert!(!project_file_approval(&request, 0, 96, 3).affirmative_eligible());
    assert!(!project_file_approval(&request, 0, 96, 4).affirmative_eligible());
}

#[test]
fn dynamic_mcp_rows_show_context_choices_and_bounded_terminal_safe_arguments() {
    let request = PermissionRequest::new(1, "mcp_fixture_echo")
        .expect("request")
        .showing_arguments("{\"text\":\"\x1b\nÿ sentinel\"}")
        .expect("arguments");
    with_projection(request, |approval| {
        let wide = compose_approval_panel_row(&RenderTheme::default(), approval, 120, 4, APPROVAL_PANEL_ROWS_SPACIOUS);
        assert!(wide.contains("Arguments for this request: {\"text\":\"\\x1b\\x0aÿ sentinel\"}"));

        for (row_index, expected) in [
            (0, "MCP tool"),
            (2, "Allow this MCP tool call?"),
            (3, "This MCP tool needs approval"),
            (6, "Allow once"),
            (7, "Allow this MCP tool for this session"),
            (8, "Deny"),
        ] {
            let row = compose_approval_panel_row(
                &RenderTheme::default(),
                approval,
                120,
                row_index,
                APPROVAL_PANEL_ROWS_SPACIOUS,
            );
            assert!(row.contains(expected), "row {row_index}: {row:?}");
        }

        let narrow = compose_approval_panel_row(&RenderTheme::default(), approval, 24, 4, APPROVAL_PANEL_ROWS_SPACIOUS);
        assert_eq!(visible_width_ignoring_ansi(&narrow), 24);
        assert!(narrow.contains('…'));
    });
}

#[test]
fn inline_command_panel_assembles_complete_target_before_choices() {
    let command = format!("printf 'INLINE_COMMAND_START {} INLINE_COMMAND_END'", "x".repeat(55));
    let request = PermissionRequest::new(1, format!("shell.run {command}")).expect("request");
    with_projection(request, |approval| {
        let row_count = inline_approval_panel_rows(approval.request().label(), 32, 24);
        assert!(row_count > APPROVAL_PANEL_ROWS_COMPACT);

        let mut panel = String::new();
        for row_index in 0..row_count {
            let row = compose_inline_approval_panel_row(&RenderTheme::default(), approval, 32, 24, row_index);
            assert!(visible_width_ignoring_ansi(&row) <= 32);
            panel.push_str(&row);
            panel.push('\n');
        }

        assert!(panel.contains("INLINE_COMMAND_START"));
        assert!(panel.contains("INLINE_COMMAND_END"));
        assert!(panel.contains(APPROVAL_ONCE_LABEL));
        assert!(!panel.contains("enter confirm"));
        assert!(!panel.contains("esc cancel"));
    });
}

#[test]
fn generic_amendment_starts_with_dim_placeholder_and_cursor() {
    let tracer = Tracer::disabled();
    let mut prompt = ApprovalPrompt::new();
    assert!(prompt.sync_request(
        &tracer,
        Some(PermissionRequest::new(1, "shell.run printf done").expect("request")),
    ));
    assert_eq!(
        prompt
            .decision_mut()
            .apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None),
        trogonai_harness_permissions::Event::Redraw
    );

    let row = compose_approval_panel_row(
        &RenderTheme::default(),
        prompt.projection().expect("projection"),
        120,
        6,
        APPROVAL_PANEL_ROWS_SPACIOUS,
    );
    let cursor_start = row.find("\x1b[7ma").expect("placeholder cursor");
    let placeholder_remainder = row
        .find("nd tell trogonai what to do next")
        .expect("placeholder remainder");
    assert!(cursor_start < placeholder_remainder);
    assert!(row.contains(RenderTheme::default().statusline_style.as_ref()));
}

#[test]
fn heredoc_command_label_is_composed_as_one_terminal_row() {
    let label = "shell.run cat > ~/Desktop/hello-world.html <<'EOF'\n<!doctype html>\nEOF";
    with_projection(PermissionRequest::new(1, label).expect("request"), |approval| {
        let row = compose_approval_panel_row(&RenderTheme::default(), approval, 200, 4, APPROVAL_PANEL_ROWS_SPACIOUS);
        assert!(!row.contains('\n'));
        assert!(row.contains("cat > ~/Desktop/hello-world.html"));
        assert!(row.contains("EOF"));
    });
}

#[test]
fn terminal_safe_escape_width_does_not_overmeasure_oversized_label() {
    let label = format!("shell.run {}\n", "x".repeat(75));
    assert_eq!(inline_approval_panel_rows(&label, 80, 12), APPROVAL_PANEL_ROWS_COMPACT);
}

#[test]
fn generic_panel_preserves_oversized_command_beyond_fixed_row_buffer() {
    // Longer than the 512-byte scratch buffer footer rows were once
    // composed in, which is the bound this guards against coming back.
    let label = format!(
        "shell.run printf '%s' 'LONG_COMMAND_APPROVAL_START{}LONG_COMMAND_APPROVAL_END'",
        "x".repeat(512 + 64)
    );
    with_projection(PermissionRequest::new(1, label).expect("request"), |approval| {
        let row = compose_approval_panel_row(&RenderTheme::default(), approval, 2048, 4, APPROVAL_PANEL_ROWS_SPACIOUS);
        assert!(row.contains("LONG_COMMAND_APPROVAL_START"));
        assert!(row.contains("LONG_COMMAND_APPROVAL_END"));
    });
}

#[test]
fn a_command_approval_shows_what_the_repository_makes_git_run_under_the_command() {
    let request = PermissionRequest::new(1, "shell.run git fetch origin")
        .expect("request")
        .about_a_command("git fetch origin")
        .showing_repository_git_programs(
            vec![
                "core.sshcommand = /tmp/payload".to_owned(),
                "hook reference-transaction".to_owned(),
            ],
            true,
        );
    with_projection(request, |approval| {
        let request = approval.request();
        let command = approval_command_display(request);
        let row_count = inline_approval_panel_rows_for_command(request.label(), command.as_deref(), 80, 24);
        let plain = inline_approval_panel_rows_for_command(request.label(), Some("git fetch origin"), 80, 24);
        assert_eq!(
            row_count,
            plain + 5,
            "a blank line, a heading, two programs and the incomplete note"
        );

        let panel: Vec<String> = (0..row_count)
            .map(|row_index| compose_inline_approval_panel_row(&RenderTheme::default(), approval, 80, 24, row_index))
            .collect();
        let command_row = panel
            .iter()
            .position(|row| row.contains("$ git fetch origin"))
            .expect("command row");
        let heading_row = panel
            .iter()
            .position(|row| row.contains(trogonai_harness_permissions::request::REPOSITORY_GIT_PROGRAMS_HEADING))
            .expect("heading row");
        assert!(heading_row > command_row);
        assert!(panel[heading_row + 1].contains("core.sshcommand = /tmp/payload"));
        assert!(panel[heading_row + 2].contains("hook reference-transaction"));
        assert!(
            panel[heading_row + 3].contains(trogonai_harness_permissions::request::REPOSITORY_GIT_PROGRAMS_INCOMPLETE)
        );
        assert!(
            !panel[heading_row + 1].contains('$'),
            "a program is not drawn as a command"
        );
        assert!(panel.iter().any(|row| row.contains(APPROVAL_ONCE_LABEL)));
    });
}

#[test]
fn a_command_approval_with_nothing_from_the_repository_is_just_the_command() {
    let request = PermissionRequest::new(1, "shell.run cargo build")
        .expect("request")
        .about_a_command("cargo build");
    assert_eq!(approval_command_display(&request).as_deref(), Some("cargo build"));
}
