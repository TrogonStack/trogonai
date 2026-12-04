use super::*;

#[test]
fn input_line_wraps_to_the_cursor_row_without_cutting_unicode() {
    let ascii = build_input_line(b"abcdefghijklmnopqrstuvwxyz", 26, 16);
    assert_eq!(ascii.line, b"  opqrstuvwxyz");
    assert_eq!(ascii.cursor_col, 15);

    let unicode = build_input_line("a😀b".as_bytes(), "a😀b".len(), 5);
    assert_eq!(unicode.line, b"  b");
    assert_eq!(unicode.cursor_col, 4);
}

#[test]
fn wrapped_row_builder_exposes_every_visual_row() {
    let input = b"abcdefgh";
    let multiline = count_multiline_info(input, input.len(), 6);
    assert_eq!(
        multiline,
        MultilineInfo {
            total_lines: 2,
            cursor_line: 1
        }
    );
    assert_eq!(
        build_input_line_for_row(input, input.len(), 0, 2, 6),
        InputLineView {
            line: "❯ abcd".as_bytes().to_vec(),
            cursor_col: 0
        }
    );
    assert_eq!(
        build_input_line_for_row(input, input.len(), 1, 2, 6),
        InputLineView {
            line: b"  efgh".to_vec(),
            cursor_col: 6
        }
    );
}

#[test]
fn hard_newlines_tabs_anchors_and_zero_width_match_visual_layout() {
    let newline = build_input_line(b"abc\ndef", 3, 20);
    assert_eq!(newline.line, "❯ abc".as_bytes());
    assert_eq!(newline.cursor_col, 6);
    assert_eq!(
        input_column_for_index(
            b"/model openai/gpt-5 high",
            "/model openai/gpt-5 high".len(),
            "/model openai/gpt-5 ".len(),
            80
        ),
        23
    );
    assert_eq!(input_column_for_index(b"\tX", 1, 1, 10), 9);
    assert_eq!(
        build_input_line(b"abc", 3, 0),
        InputLineView {
            line: Vec::new(),
            cursor_col: 1
        }
    );
}

#[test]
fn theme_initialization_tracks_background_and_truecolor() {
    let mut theme = RenderTheme::new(true, None);
    assert!(theme.is_light());
    assert_eq!(theme.subtitle_style.as_ref(), "\x1b[1;38;5;235m");
    assert_eq!(theme.code_theme(), CodeTheme::Light);

    theme.init_theme(false, Some(TerminalRgb::new(20, 21, 22)));
    assert!(!theme.theme_needs_update(false, None));
    assert!(!theme.theme_needs_update(false, Some(TerminalRgb::new(20, 21, 22))));
    assert!(theme.theme_needs_update(false, Some(TerminalRgb::new(21, 21, 22))));
    theme.set_truecolor_support(false);
    theme.init_theme(false, Some(TerminalRgb::new(20, 21, 22)));
    assert_eq!(theme.diff_added_marker_style, theme.theme.diff_added_marker_fallback);
}

#[test]
fn welcome_message_accepts_version_from_the_composition_root() {
    let theme = RenderTheme::default();
    assert_eq!(
        welcome_message("1.2.3", &theme),
        "\x1b[1;38;5;255mTrogonAI Agent\x1b[0m\x1b[38;5;245m v1.2.3 · Run /help for commands\x1b[0m\n\n"
    );
}

#[test]
fn welcome_message_keeps_only_the_app_name_bright() {
    let theme = RenderTheme::default();
    let build_label = write_build_label(
        BuildLabelInput {
            channel: Channel::Stable,
            version: "1.2.3",
            revision: "",
        },
        &theme,
    );
    assert_eq!(
        welcome_message_with_build(
            BuildLabelInput {
                channel: Channel::Stable,
                version: "1.2.3",
                revision: "",
            },
            &theme,
        ),
        format!(
            "{}TrogonAI Agent{}{} {build_label} · Run /help for commands{RESET_STYLE}\n\n",
            theme.subtitle_style, RESET_STYLE, theme.dim_style
        )
    );
}

#[test]
fn build_label_stays_bare_on_the_stable_channel() {
    let theme = RenderTheme::default();
    assert_eq!(
        write_build_label(
            BuildLabelInput {
                channel: Channel::Stable,
                version: "0.0.4",
                revision: "abcdef123456",
            },
            &theme,
        ),
        "v0.0.4"
    );
}

#[test]
fn dev_build_label_carries_the_commit_and_restores_the_dim_run_after_the_tag() {
    let theme = RenderTheme::default();
    assert_eq!(
        write_build_label(
            BuildLabelInput {
                channel: Channel::Dev,
                version: "0.0.5",
                revision: "abcdef123456",
            },
            &theme,
        ),
        format!("v0.0.5-abcdef1 {}[dev]{}", theme.hint_style, theme.dim_style)
    );
}

#[test]
fn dev_build_label_drops_an_unresolved_revision() {
    let theme = RenderTheme::default();
    assert_eq!(
        write_build_label(
            BuildLabelInput {
                channel: Channel::Dev,
                version: "0.0.5",
                revision: "unknown",
            },
            &theme,
        ),
        format!("v0.0.5 {}[dev]{}", theme.hint_style, theme.dim_style)
    );
}

#[test]
fn hint_line_preserves_segment_order_styling_and_visible_clipping() {
    let theme = RenderTheme::default();
    let effort: ReasoningEffort = "low".parse().expect("valid effort");
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: false,
            model: "anthropic/claude-opus-4.8",
            permission_mode: PermissionMode::Auto,
            queued_count: 2,
            fast_mode: true,
            model_supports_fast: true,
            effort: &effort,
            model_supports_effort: true,
            statusline: StatuslineItems {
                sandbox_label: Some("none"),
                context_used: 43_000,
                context_total: Some(1_000_000),
                session_title: Some("add a session name display"),
                ..StatuslineItems::default()
            },
            width: 256,
            output_capacity: 256,
        },
        &theme,
    );
    assert_eq!(
        line,
        format!(
            "run /login · queued 2 · {}auto{} · opus 4.8 · low · ⚡︎ · add a session name display · sandbox:none · 43k/1000k 4%",
            theme.permission_auto_style, theme.statusline_style
        )
    );

    let clipped = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "openai/gpt-4o",
            permission_mode: PermissionMode::Auto,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: false,
            statusline: StatuslineItems::default(),
            width: 13,
            output_capacity: 128,
        },
        &theme,
    );
    assert_eq!(visible_width_ignoring_ansi(&clipped), 13);
    assert!(clipped.ends_with("gpt-4o"));
}

#[test]
fn hint_line_skips_a_segment_that_does_not_fit_the_output_buffer() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "anthropic/claude-opus-4.7",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: true,
            model_supports_fast: true,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: true,
            statusline: StatuslineItems::default(),
            width: 80,
            output_capacity: 16,
        },
        &theme,
    );
    assert_eq!(line, "ask · opus 4.7");
}

#[test]
fn resume_handoff_wraps_only_when_the_full_instruction_does_not_fit() {
    let dark = RenderTheme::default();
    let single = "Continue session with: trogonai-agent --resume rust-session-123";
    assert_eq!(
        format_resume_handoff("rust-session-123", single.len() as u16, &dark),
        "\x1b[38;5;245mContinue session with: trogonai-agent --resume rust-session-123\x1b[0m\n"
    );
    assert_eq!(
        format_resume_handoff("rust-session-123", single.len() as u16 - 1, &dark),
        "\x1b[38;5;245mContinue session with:\n  trogonai-agent --resume rust-session-123\x1b[0m\n"
    );
    let light = RenderTheme::new(true, None);
    assert!(format_resume_handoff("rust-session-123", 80, &light).starts_with("\x1b[38;5;247m"));
}

#[test]
fn printable_ascii_includes_space_through_tilde_only() {
    assert!(!is_printable_ascii(31));
    assert!(is_printable_ascii(32));
    assert!(is_printable_ascii(126));
    assert!(!is_printable_ascii(127));
}

#[test]
fn hint_line_shows_full_context_usage() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "anthropic/claude-opus-4.8",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: true,
            statusline: StatuslineItems {
                context_used: 43_000,
                context_total: Some(1_000_000),
                ..StatuslineItems::default()
            },
            width: 80,
            output_capacity: 128,
        },
        &theme,
    );
    assert_eq!(line, "ask · opus 4.8 · 43k/1000k 4%");
}

#[test]
fn hint_line_shows_the_plan_limit_after_context_usage() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "kimi-k3",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: true,
            statusline: StatuslineItems {
                context_used: 43_000,
                context_total: Some(1_000_000),
                plan_limit: Some("Go 5h 30%, resets in 2h 13m"),
                ..StatuslineItems::default()
            },
            width: 80,
            output_capacity: 128,
        },
        &theme,
    );
    assert_eq!(line, "ask · kimi-k3 · 43k/1000k 4% · Go 5h 30%, resets in 2h 13m");
}

#[test]
fn hint_line_shows_context_usage_without_a_known_total() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "openai/gpt-5",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: false,
            statusline: StatuslineItems {
                context_used: 163_000,
                ..StatuslineItems::default()
            },
            width: 80,
            output_capacity: 128,
        },
        &theme,
    );
    assert_eq!(line, "ask · gpt-5 · 163k");
}

#[test]
fn hint_line_shows_the_workspace_and_git_branch() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "openai/gpt-5",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: false,
            statusline: StatuslineItems {
                workspace_label: "/workspace/code/trogonai",
                git_branch: Some("feature/statusline"),
                ..StatuslineItems::default()
            },
            width: 100,
            output_capacity: 256,
        },
        &theme,
    );
    assert_eq!(line, "ask · gpt-5 · /workspace/code/trogonai (feature/statusline)");
}

#[test]
fn hint_line_keeps_workspace_and_branch_readable_at_narrow_widths() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "openai/gpt-5",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: false,
            statusline: StatuslineItems {
                workspace_label: "/a/very/long/path/to/trogonai-repo",
                git_branch: Some("feature/statusline"),
                ..StatuslineItems::default()
            },
            width: 36,
            output_capacity: 256,
        },
        &theme,
    );
    assert_eq!(visible_width_ignoring_ansi(&line), 36);
    assert!(line.starts_with("ask · gpt-5 · "));
    assert!(line.contains("…ai-repo"));
    assert!(line.contains("feature/"));
    assert!(line.ends_with("…)"));
}

#[test]
fn hint_line_workspace_identity_does_not_displace_existing_status_segments() {
    let theme = RenderTheme::default();
    let effort: ReasoningEffort = "xhigh".parse().expect("valid effort");
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "anthropic/claude-opus-4.8",
            permission_mode: PermissionMode::Auto,
            queued_count: 0,
            fast_mode: true,
            model_supports_fast: true,
            effort: &effort,
            model_supports_effort: true,
            statusline: StatuslineItems {
                workspace_label: "/a/very/long/path/to/the/active/workspace",
                git_branch: Some("feature/statusline"),
                context_used: 1_000,
                context_total: Some(100_000),
                ..StatuslineItems::default()
            },
            width: 60,
            output_capacity: 256,
        },
        &theme,
    );
    assert!(line.contains("xhigh"));
    assert!(line.contains('⚡'));
    assert!(line.contains("1k/100k 1%"));
}

#[test]
fn hint_line_shows_a_non_git_workspace_without_branch_punctuation() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "openai/gpt-5",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: false,
            statusline: StatuslineItems {
                workspace_label: "/tmp/plain-workspace",
                ..StatuslineItems::default()
            },
            width: 80,
            output_capacity: 128,
        },
        &theme,
    );
    assert_eq!(line, "ask · gpt-5 · /tmp/plain-workspace");
}

#[test]
fn hint_line_labels_detached_head() {
    let theme = RenderTheme::default();
    let line = build_hint_line(
        HintLine {
            awaiting_permission: false,
            has_api_key: true,
            model: "openai/gpt-5",
            permission_mode: PermissionMode::Ask,
            queued_count: 0,
            fast_mode: false,
            model_supports_fast: false,
            effort: &ReasoningEffort::Auto,
            model_supports_effort: false,
            statusline: StatuslineItems {
                workspace_label: "/tmp/trogonai",
                git_branch: Some("detached:0123456789ab"),
                ..StatuslineItems::default()
            },
            width: 80,
            output_capacity: 128,
        },
        &theme,
    );
    assert_eq!(line, "ask · gpt-5 · /tmp/trogonai (detached:0123456789ab)");
}
