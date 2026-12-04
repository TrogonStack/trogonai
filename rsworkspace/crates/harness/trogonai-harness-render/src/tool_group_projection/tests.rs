use trogonai_harness_types::{StepId, ToolActivityKind, ToolPresentationGroupId, TurnId};

use super::*;
use crate::transcript_blocks::AssistantTurnSegments;

fn raw(id: u32, bytes: &str, class: RawEntryClass) -> TranscriptEntry {
    TranscriptEntry::RawBytes {
        id,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: bytes.as_bytes().to_vec(),
        class,
        lifecycle_pinned: false,
    }
}

fn detail(id: u32, name: &str, kind: ToolActivityKind) -> ToolDetailRecord {
    ToolDetailRecord {
        entry_id: id,
        created_at_ms: 0,
        tool_name: name.to_owned(),
        captured_command: false,
        activity_kind: Some(kind),
        arguments_json: None,
        result: None,
        result_handle: None,
        command_artifact_handle: None,
        command_output_replay: None,
        command_process_presentation: None,
        command_display: None,
        command_action_label: None,
        outcome: None,
        fallback_disposition: None,
        lifecycle_id: None,
        presentation_group_id: None,
        command_output_entry_id: None,
    }
}

fn override_bytes(action: &ProjectionAction) -> &[u8] {
    match action {
        ProjectionAction::Override { bytes, .. } => bytes,
        _ => panic!("expected override"),
    }
}

fn without_sgr(bytes: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if !skip_sgr_sequence(bytes, &mut index) {
            plain.push(bytes[index]);
            index += 1;
        }
    }
    plain
}

#[test]
fn summary_uses_semantic_category_order_and_outcomes() {
    let entries = [
        raw(1, "\u{25cf} Read runtime.zig\n", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} Edited main.zig\n", RawEntryClass::ToolStatus),
        raw(3, "\u{25cf} Ran cargo test\n", RawEntryClass::ToolStatus),
    ];
    let mut details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(2, "edit_file", ToolActivityKind::Edit),
        detail(3, "run_command", ToolActivityKind::Command),
    ];
    details[0].outcome = Some(ToolOutcomeKind::Completed);
    details[1].outcome = Some(ToolOutcomeKind::Failed);
    details[2].outcome = Some(ToolOutcomeKind::Completed);
    let projection = build(&entries, &details, 120);
    assert_eq!(
        override_bytes(&projection.entry_actions[0]),
        "\u{25cf} 3 tool calls \u{b7} 1 read \u{b7} 1 edit \u{b7} 1 command \u{b7} 1 failed\n\
             \u{251c} Read runtime.zig\n\u{251c} Edited main.zig\n\u{2514} Ran \x1b[38;5;252mcargo\x1b[39m test"
            .as_bytes()
    );
    assert_eq!(projection.entry_actions[1], ProjectionAction::Hide);
    assert_eq!(projection.entry_actions[2], ProjectionAction::Hide);
}

#[test]
fn grouped_subagent_status_connects_middle_continuation_rows() {
    let entries = [
        raw(
            1,
            "\u{25cf} Subagent working \u{b7} inspect auth\n  gpt-test \u{b7} high\n",
            RawEntryClass::ToolStatus,
        ),
        raw(
            2,
            "\u{25cf} Subagent working \u{b7} inspect auth\n  gpt-test \u{b7} high\n",
            RawEntryClass::ToolStatus,
        ),
    ];
    let details = [
        detail(1, "subagent", ToolActivityKind::Subagent),
        detail(2, "subagent", ToolActivityKind::Subagent),
    ];

    let projection = build_styled(&entries, &details, 120, SummaryStyle::default(), Styles::default());

    assert_eq!(
        override_bytes(&projection.entry_actions[0]),
        "\u{25cf} 2 tool calls \u{b7} 2 subagents\n\
             \u{251c} Subagent working \u{b7} inspect auth\n\
             \u{2502} gpt-test \u{b7} high\n\
             \u{2514} Subagent working \u{b7} inspect auth\n  gpt-test \u{b7} high"
            .as_bytes()
    );
}

#[test]
fn mcp_counts_keep_their_grammar_in_compact_and_full_projections() {
    for (count, label) in [(1, "1 MCP call"), (2, "2 MCP calls")] {
        let mut entries = vec![raw(1, "Ran a shell command\n", RawEntryClass::ToolStatus)];
        entries.extend((2..=count + 1).map(|id| raw(id, "Called the server\n", RawEntryClass::ToolStatus)));
        let mut details = vec![detail(1, "shell", ToolActivityKind::Command)];
        details.extend((2..=count + 1).map(|id| detail(id, "mcp_docs_read", ToolActivityKind::Mcp)));
        let compact = build_styled(&entries, &details, 120, SummaryStyle::default(), Styles::default());
        let full = build_expanded_styled_interruptible::<fn() -> bool>(
            &entries,
            &details,
            120,
            SummaryStyle::default(),
            Styles::default(),
            None,
        )
        .expect("full projection");
        for projection in [compact, full] {
            let output = String::from_utf8_lossy(override_bytes(&projection.entry_actions[0]));
            assert!(output.contains(label), "{output}");
            assert!(output.contains("1 command"), "{output}");
        }
    }
}

#[test]
fn subagent_counts_keep_their_grammar_in_compact_and_full_projections() {
    for (commands, subagents, expected) in [
        (1, 1, "\u{25cf} 2 tool calls \u{b7} 1 command \u{b7} 1 subagent"),
        (2, 3, "\u{25cf} 5 tool calls \u{b7} 3 subagents \u{b7} 2 commands"),
        (2, 2, "\u{25cf} 4 tool calls \u{b7} 2 commands \u{b7} 2 subagents"),
        (0, 2, "\u{25cf} 2 tool calls \u{b7} 2 subagents"),
    ] {
        let mut entries = Vec::new();
        let mut details = Vec::new();
        for index in 0..commands + subagents {
            let id = index + 1;
            let (name, kind, text) = if index < commands {
                ("run_command", ToolActivityKind::Command, "\u{25cf} Ran cargo test\n")
            } else {
                ("subagent", ToolActivityKind::Subagent, "\u{25cf} Subagent finished\n")
            };
            entries.push(raw(id, text, RawEntryClass::ToolStatus));
            details.push(detail(id, name, kind));
        }
        let compact = build_styled(&entries, &details, 120, SummaryStyle::default(), Styles::default());
        let full = build_expanded_styled_interruptible::<fn() -> bool>(
            &entries,
            &details,
            120,
            SummaryStyle::default(),
            Styles::default(),
            None,
        )
        .expect("the full projection has no pending input");
        let relationships = build_expanded_relationships_interruptible::<fn() -> bool>(&entries, &details, None)
            .expect("full relationships have no pending input");
        let cached_full = materialize_expanded_relationships_range_interruptible::<fn() -> bool>(
            &relationships,
            0,
            120,
            SummaryStyle::default(),
            None,
        )
        .expect("cached full projection has no pending input");
        for projection in [compact, full, cached_full] {
            let header = override_bytes(&projection.entry_actions[0])
                .split(|byte| *byte == b'\n')
                .next()
                .expect("the group has a header");
            assert_eq!(header, expected.as_bytes());
        }
    }
}

#[test]
fn collapsed_tool_groups_render_only_the_summary_header() {
    let entries = [
        raw(1, "\u{25cf} Read runtime.zig\n", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} Running cargo test\n", RawEntryClass::ToolStatus),
    ];
    let details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(2, "run_command", ToolActivityKind::Command),
    ];
    let projection = build_styled_focused(
        &entries,
        &details,
        120,
        None,
        true,
        SummaryStyle::default(),
        Styles::default(),
    );
    assert_eq!(
        override_bytes(&projection.entry_actions[0]),
        "\u{25cf} 2 tool calls \u{b7} 1 read \u{b7} 1 command".as_bytes()
    );
}

#[test]
fn trailing_diff_stats_reapply_add_and_remove_marker_styles() {
    let styles = Styles {
        diff_added_marker_style: b"[G]",
        diff_removed_marker_style: b"[R]",
        ..Styles::default()
    };

    assert_eq!(
        accent_trailing_diff_stats(b"Wrote note.txt +143", b"", styles),
        b"Wrote note.txt [G]+143\x1b[0m"
    );
    assert_eq!(
        accent_trailing_diff_stats(b"Edited main.rs -27", b"", styles),
        b"Edited main.rs [R]-27\x1b[0m"
    );
    assert_eq!(
        accent_trailing_diff_stats(b"Edited main.rs +12 / -3", b"[dim]", styles),
        b"Edited main.rs [G]+12\x1b[0m[dim] / [R]-3\x1b[0m"
    );
    assert_eq!(
        accent_trailing_diff_stats(b"Read runtime.rs", b"", styles),
        b"Read runtime.rs"
    );
    assert_eq!(
        accent_trailing_diff_stats(b"Wrote notes v2", b"", styles),
        b"Wrote notes v2"
    );
    assert_eq!(
        accent_trailing_diff_stats(
            b"Wrote note.txt +143",
            b"",
            Styles {
                diff_added_marker_style: b"",
                diff_removed_marker_style: b"",
                ..Styles::default()
            }
        ),
        b"Wrote note.txt +143"
    );
}

#[test]
fn grouped_file_mutations_keep_diff_count_accents() {
    let entries = [
        raw(
            1,
            "\u{25cf} Wrote note.txt \x1b[32m+143\x1b[0m\n",
            RawEntryClass::ToolStatus,
        ),
        raw(
            2,
            "\u{25cf} Edited main.rs \x1b[32m+12\x1b[0m / \x1b[31m-3\x1b[0m\n",
            RawEntryClass::ToolStatus,
        ),
    ];
    let details = [
        detail(1, "write_file", ToolActivityKind::Write),
        detail(2, "edit_file", ToolActivityKind::Edit),
    ];
    let styles = Styles {
        diff_added_marker_style: b"[G]",
        diff_removed_marker_style: b"[R]",
        ..Styles::default()
    };
    let projection = build_with_style_and_stats::<fn() -> bool>(
        &entries,
        &details,
        120,
        None,
        false,
        SummaryStyle::default(),
        styles,
        ProjectionMode::Compact,
        None,
        None,
    )
    .expect("projection");
    assert_eq!(
        override_bytes(&projection.entry_actions[0]),
        b"\xe2\x97\x8f 2 tool calls \xc2\xb7 1 write \xc2\xb7 1 edit\n\
              \xe2\x94\x9c Wrote note.txt [G]+143\x1b[0m\n\
              \xe2\x94\x94 Edited main.rs [G]+12\x1b[0m / [R]-3\x1b[0m"
    );
}

#[test]
fn prose_prefixed_command_rows_highlight_only_the_trailing_stored_command() {
    let command = "cat AGENTS.md && printf done";
    let entries = [
        raw(1, "\u{25cf} Ran echo ok\n", RawEntryClass::ToolStatus),
        raw(
            2,
            &format!("\u{21bb} Reading project instructions before continuing: {command}\n"),
            RawEntryClass::ToolStatus,
        ),
    ];
    let mut details = [
        detail(1, "shell", ToolActivityKind::Command),
        detail(2, "shell", ToolActivityKind::Command),
    ];
    details[0].captured_command = true;
    details[0].command_display = Some("echo ok".to_owned());
    details[0].command_action_label = Some("Ran".to_owned());
    details[0].outcome = Some(ToolOutcomeKind::Completed);
    details[0].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 0 });
    details[1].command_display = Some(command.to_owned());
    details[1].outcome = Some(ToolOutcomeKind::Deferred);

    let projection = build(&entries, &details, 200);
    let rows = String::from_utf8(override_bytes(&projection.entry_actions[0]).to_vec()).expect("utf8");

    assert!(
        rows.contains("\n\u{2514} Reading project instructions before continuing: \x1b[38;5;252mcat\x1b[39m"),
        "{rows:?}"
    );
    assert!(rows.contains("\x1b[38;5;252m&&\x1b[39m"));
    assert!(rows.contains("\x1b[38;5;252mprintf\x1b[39m"));
}

#[test]
fn minimal_tool_groups_keep_instruction_refresh_neutral_and_denials_visible() {
    let entries = [
        raw(
            1,
            "\u{2298} Denied by auto agent zig build\n",
            RawEntryClass::ToolStatus,
        ),
        raw(
            2,
            "\u{21bb} Reading project instructions before continuing: runtime.zig\n",
            RawEntryClass::ToolStatus,
        ),
    ];
    let mut details = [
        detail(1, "terminal", ToolActivityKind::Command),
        detail(2, "read_file", ToolActivityKind::Read),
    ];
    details[0].outcome = Some(ToolOutcomeKind::Denied);
    details[1].outcome = Some(ToolOutcomeKind::Deferred);

    let projection = build(&entries, &details, 120);

    assert_eq!(
        String::from_utf8(override_bytes(&projection.entry_actions[0]).to_vec()).expect("utf8"),
        "\u{25cf} 2 tool calls \u{b7} 1 read \u{b7} 1 command \u{b7} 1 denied\n\
             \u{251c} Denied by auto agent \x1b[38;5;252mzig\x1b[39m build\n\
             \u{2514} Reading project instructions before continuing: runtime.zig"
    );
}

#[test]
fn minimal_tool_group_counts_instruction_refresh_attempts_without_failure_counts() {
    let mut record = detail(1, "shell", ToolActivityKind::Command);
    record.outcome = Some(ToolOutcomeKind::Deferred);
    let mut summary = Summary::default();
    for _ in 0..3 {
        observe_tool(&mut summary, Some(&record));
    }

    assert_eq!(
        format_group_header(summary, 120, SummaryStyle::default()),
        b"\xe2\x97\x8f 3 tool calls \xc2\xb7 3 commands"
    );
}

#[test]
fn a_known_multiword_label_stays_ahead_of_the_command_without_a_recorded_label() {
    let mut record = detail(1, "shell", ToolActivityKind::Command);
    assert_eq!(
        command_phrase_split(b"Denied by auto agent zig build", &record),
        Some("Denied by auto agent".len())
    );
    assert_eq!(command_phrase_split(b"Ran zig build", &record), Some(3));
    record.command_action_label = Some("Observed".to_owned());
    assert_eq!(
        command_phrase_split(b"Timed out sleep 5", &record),
        Some("Timed out".len())
    );
}

#[test]
fn numeric_command_flags_and_untyped_status_suffixes_stay_plain() {
    let entries = [
        raw(1, "\u{25cf} Ran cat log.txt | head -80\n", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} Wrote detached.txt +7\n", RawEntryClass::ToolStatus),
    ];
    let details = [detail(1, "shell", ToolActivityKind::Command)];
    let projection = build(&entries, &details, 120);
    let output = override_bytes(&projection.entry_actions[0]);
    let text = String::from_utf8(output.to_vec()).expect("utf8");
    let plain = crate::transcript_blocks::strip_ansi(&text);
    assert!(plain.contains("Ran cat log.txt | head -80"));
    assert!(text.ends_with("\u{2514} Wrote detached.txt +7"));
    assert!(text.contains("\x1b[38;5;250m-80\x1b[39m"));
}

#[test]
fn styled_summary_clipping_uses_visible_width_and_closes_sgr() {
    let before_style = clip_summary(b"\xe2\x94\x9c Wrote a/very/long/path \x1b[32m+143\x1b[0m", 20);
    assert!(visible_width_ignoring_ansi(&String::from_utf8_lossy(&before_style)) <= 20);
    assert!(!before_style.contains(&0x1b));

    let inside_style = clip_summary(b"\xe2\x94\x9c Wrote x \x1b[32m+143\x1b[0m", 13);
    assert!(visible_width_ignoring_ansi(&String::from_utf8_lossy(&inside_style)) <= 13);
    assert!(inside_style.ends_with(b"\x1b[0m"));
}

#[test]
fn focused_tool_is_counted_but_omitted_from_stable_children() {
    let entries = [
        raw(1, "\u{25cf} Read runtime.zig\n", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} Running cargo test\n", RawEntryClass::ToolStatus),
    ];
    let details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(2, "run_command", ToolActivityKind::Command),
    ];
    let projection = build_styled_focused(
        &entries,
        &details,
        120,
        Some(2),
        false,
        SummaryStyle::default(),
        Styles::default(),
    );
    assert_eq!(
        override_bytes(&projection.entry_actions[0]),
        "\u{25cf} 2 tool calls \u{b7} 1 read \u{b7} 1 command\n\u{251c} Read runtime.zig".as_bytes()
    );
}

#[test]
fn ask_activity_remains_outside_tool_groups() {
    let entries = [
        raw(1, "question", RawEntryClass::ToolStatus),
        raw(2, "read", RawEntryClass::ToolStatus),
    ];
    let details = [
        detail(1, "ask_user_question", ToolActivityKind::Ask),
        detail(2, "read_file", ToolActivityKind::Read),
    ];
    let projection = build(&entries, &details, 120);
    assert_eq!(projection.entry_actions[0], ProjectionAction::Keep);
    assert_eq!(
        override_bytes(&projection.entry_actions[1]),
        "\u{25cf} 1 tool call \u{b7} 1 read\n\u{2514} read_file".as_bytes()
    );
}

#[test]
fn raw_ask_name_requires_the_exact_status_label() {
    let entries = [
        raw(1, "\u{25cf} Reading /tmp/ask_user_question", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} ask_user_question\x1b[0m\n", RawEntryClass::ToolStatus),
        raw(3, "read", RawEntryClass::ToolStatus),
    ];
    let details = [detail(3, "read_file", ToolActivityKind::Read)];
    let projection = build(&entries, &details, 120);
    assert!(matches!(projection.entry_actions[0], ProjectionAction::Override { .. }));
    assert_eq!(projection.entry_actions[1], ProjectionAction::Keep);
    assert!(matches!(projection.entry_actions[2], ProjectionAction::Override { .. }));
}

#[test]
fn command_process_exit_and_signal_failures_are_counted() {
    let entries = [
        raw(1, "\u{25cf} Ran success", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} Ran exit", RawEntryClass::ToolStatus),
        raw(3, "\u{25cf} Ran signal", RawEntryClass::ToolStatus),
    ];
    let mut details = [
        detail(1, "run_command", ToolActivityKind::Command),
        detail(2, "run_command", ToolActivityKind::Command),
        detail(3, "run_command", ToolActivityKind::Command),
    ];
    for record in &mut details {
        record.outcome = Some(ToolOutcomeKind::Completed);
    }
    details[0].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 0 });
    details[1].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 7 });
    details[2].command_process_presentation = Some(CommandProcessOutcome::Signaled { signal: 9 });
    let projection = build(&entries, &details, 120);
    assert!(
        override_bytes(&projection.entry_actions[0])
            .windows(b"2 failed".len())
            .any(|window| window == b"2 failed")
    );
}

#[test]
fn minimal_command_timeout_uses_its_typed_cause_in_the_row_and_group() {
    let entries = [raw(1, "\u{25cf} Timed out sleep 5\n", RawEntryClass::ToolStatus)];
    let mut details = [detail(1, "run_command", ToolActivityKind::Command)];
    details[0].outcome = Some(ToolOutcomeKind::Failed);
    details[0].command_process_presentation = Some(CommandProcessOutcome::TimedOut);
    let projection = build(&entries, &details, 120);
    assert_eq!(
        override_bytes(&projection.entry_actions[0]),
        "\u{25cf} 1 tool call \u{b7} 1 command \u{b7} 1 timed out\n\u{2514} Timed out \x1b[38;5;252msleep\x1b[39m 5"
            .to_string()
            .as_bytes()
    );
}

#[test]
fn truncated_command_status_reprojects_from_retained_command_metadata() {
    let command = "printf alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta";
    let entries = [raw(
        1,
        "\u{25cf} Installed skill printf alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-...\n",
        RawEntryClass::ToolStatus,
    )];
    let mut details = [detail(1, "run_command", ToolActivityKind::Command)];
    details[0].captured_command = true;
    details[0].outcome = Some(ToolOutcomeKind::Completed);
    details[0].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 0 });
    details[0].command_display = Some(command.to_owned());
    details[0].command_action_label = Some("Installed skill".to_owned());
    let projection = build(&entries, &details, 240);
    assert_eq!(
        without_sgr(override_bytes(&projection.entry_actions[0])),
        format!("\u{25cf} 1 tool call \u{b7} 1 command\n\u{2514} Installed skill {command}").into_bytes()
    );
    assert!(override_bytes(&projection.entry_actions[0]).contains(&0x1b));
}

#[test]
fn completed_session_and_tty_command_rows_reproject_stored_commands() {
    let tty_command = format!("bun run {}", "pipeline-stage-".repeat(10));
    let observe_command = format!("npm run {}", "dev-server-".repeat(12));
    let entries = [
        raw(
            1,
            "\u{25cf} Ran\x1b[0m \x1b[38;5;245mbun run pipeline-stage-pipeline-stage-pipeline-stage-pipeline-stage-pipeline-stage-pipeline-stage-pipeli...\x1b[0m\n",
            RawEntryClass::ToolStatus,
        ),
        raw(
            2,
            "\u{25cf} Observed\x1b[0m \x1b[38;5;245mnpm run dev-server-dev-server-dev-server-dev-server-dev-server-dev-server-dev-server-dev-server-dev-s...\x1b[0m\n",
            RawEntryClass::ToolStatus,
        ),
    ];
    let mut details = [
        detail(1, "shell", ToolActivityKind::Command),
        detail(2, "shell", ToolActivityKind::Command),
    ];
    details[0].captured_command = false;
    details[0].outcome = Some(ToolOutcomeKind::Completed);
    details[0].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 0 });
    details[0].command_display = Some(tty_command.clone());
    details[0].command_action_label = Some("Ran".to_owned());
    details[1].captured_command = false;
    details[1].outcome = Some(ToolOutcomeKind::Completed);
    details[1].command_display = Some(observe_command.clone());
    details[1].command_action_label = Some("Observed".to_owned());

    let narrow = build(&entries, &details, 80);
    let narrow_rows = override_bytes(&narrow.entry_actions[0]);
    let mut lines = narrow_rows.split(|byte| *byte == b'\n');
    let _header = lines.next();
    let narrow_tty = lines.next().expect("tty child");
    let narrow_observe = lines.next().expect("observe child");
    assert!(narrow_tty.starts_with(b"\xE2\x94\x9C Ran \x1b[38;5;252mbun\x1b[39m run pipeline-stage-"));
    assert!(narrow_tty.ends_with("\u{2026}\x1b[0m".as_bytes()));
    assert!(visible_width_ignoring_ansi(std::str::from_utf8(narrow_tty).expect("utf8")) <= 80);
    assert!(narrow_observe.starts_with(b"\xE2\x94\x94 Observed \x1b[38;5;252mnpm\x1b[39m run dev-server-"));
    assert!(narrow_observe.ends_with("\u{2026}\x1b[0m".as_bytes()));
    assert!(!narrow_rows.windows(3).any(|window| window == b"..."));

    let wide = build(&entries, &details, 400);
    assert_eq!(
            override_bytes(&wide.entry_actions[0]),
            format!(
                "\u{25cf} 2 tool calls \u{b7} 2 commands\n\u{251c} Ran \x1b[38;5;252mbun\x1b[39m run {}\n\u{2514} Observed \x1b[38;5;252mnpm\x1b[39m run {}",
                "pipeline-stage-".repeat(10),
                "dev-server-".repeat(12),
            )
            .as_bytes()
        );
}

#[test]
fn expanded_group_children_reproject_stored_commands() {
    let command = format!("bun run {}", "pipeline-stage-".repeat(10));
    let entries = [raw(
        1,
        "\u{25cf} Ran\x1b[0m \x1b[38;5;245mbun run pipeline-stage-pipeline-stage-pipeline-stage-pipeline-stage-pipeline-stage-pipeline-stage-pipeli...\x1b[0m\n",
        RawEntryClass::ToolStatus,
    )];
    let mut details = [detail(1, "shell", ToolActivityKind::Command)];
    details[0].captured_command = false;
    details[0].outcome = Some(ToolOutcomeKind::Completed);
    details[0].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 0 });
    details[0].command_display = Some(command.clone());
    details[0].command_action_label = Some("Ran".to_owned());

    let wide = build_expanded_styled_interruptible::<fn() -> bool>(
        &entries,
        &details,
        400,
        SummaryStyle::default(),
        Styles::default(),
        None,
    )
    .expect("expanded projection");
    assert_eq!(
        override_bytes(&wide.entry_actions[0]),
        format!(
            "\u{25cf} 1 tool call \u{b7} 1 command\n\u{2514} Ran \x1b[38;5;252mbun\x1b[39m run {}",
            "pipeline-stage-".repeat(10)
        )
        .as_bytes()
    );

    let narrow = build_expanded_styled_interruptible::<fn() -> bool>(
        &entries,
        &details,
        80,
        SummaryStyle::default(),
        Styles::default(),
        None,
    )
    .expect("expanded projection");
    let bytes = override_bytes(&narrow.entry_actions[0]);
    assert!(!contains(bytes, "\u{2026}".as_bytes()));
    assert!(!contains(bytes, b"..."));
    let painted = PaintedRows::new(bytes, 80);
    assert!(painted.rows > 2);
    assert_eq!(
        painted.tree_text(2, painted.rows),
        without_spaces(&format!("Ran {command}"))
    );
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn without_spaces(text: &str) -> String {
    text.chars().filter(|character| *character != ' ').collect()
}

struct PaintedRows {
    grid: trogonai_harness_terminal::engine::Grid,
    cols: u16,
    rows: u16,
}

impl PaintedRows {
    fn new(bytes: &[u8], cols: u16) -> Self {
        let lines = bytes.split(|byte| *byte == b'\n').collect::<Vec<_>>();
        for line in &lines {
            assert!(
                visible_width_ignoring_ansi(&String::from_utf8_lossy(line)) <= usize::from(cols),
                "row wider than {cols} columns: {:?}",
                String::from_utf8_lossy(line)
            );
        }
        let rows = u16::try_from(lines.len()).expect("row count");
        let mut grid = trogonai_harness_terminal::engine::Grid::new(cols, rows).expect("valid grid");
        grid.feed(bytes).expect("valid terminal output");
        Self { grid, cols, rows }
    }

    fn cell(&self, row: u16, col: u16) -> trogonai_harness_terminal::engine::cell::Cell {
        self.grid.cell_at(row, col).expect("cell inside the grid")
    }

    fn row_starting_with(&self, from: u16, glyph: char) -> Option<u16> {
        (from..=self.rows).find(|row| self.cell(*row, 1).codepoint == glyph)
    }

    fn last_content_cell(&self, row: u16) -> trogonai_harness_terminal::engine::cell::Cell {
        let mut col = self.cols;
        while col > 1 {
            let cell = self.cell(row, col);
            if cell.width > 0 && cell.codepoint != ' ' {
                return cell;
            }
            col -= 1;
        }
        self.cell(row, 1)
    }

    fn tree_text(&self, first: u16, last: u16) -> String {
        let mut painted = String::new();
        for row in first..=last {
            let mut text = String::new();
            self.grid.row_text_trimmed(row, &mut text);
            let text = ["\u{251c}", "\u{2514}", "\u{2502}"]
                .iter()
                .find_map(|glyph| text.strip_prefix(glyph))
                .unwrap_or(&text);
            painted.extend(text.chars().filter(|character| *character != ' '));
        }
        painted
    }
}

#[test]
fn expanded_rows_wrap_under_their_tree_rail_and_keep_command_styling() {
    let first_command = "printf 'alpha beta gamma delta epsilon zeta eta theta'";
    let last_command = "printf 'iota kappa lambda mu nu xi omicron pi rho'";
    let entries = [
        raw(
            1,
            &format!("\u{25cf} Ran\x1b[0m \x1b[38;5;245m{first_command}\x1b[0m\n"),
            RawEntryClass::ToolStatus,
        ),
        raw(
            2,
            &format!("\u{25cf} Ran\x1b[0m \x1b[38;5;245m{last_command}\x1b[0m\n"),
            RawEntryClass::ToolStatus,
        ),
    ];
    let mut details = [
        detail(1, "shell", ToolActivityKind::Command),
        detail(2, "shell", ToolActivityKind::Command),
    ];
    for (record, command) in details.iter_mut().zip([first_command, last_command]) {
        record.command_display = Some(command.to_owned());
        record.command_action_label = Some("Ran".to_owned());
        record.outcome = Some(ToolOutcomeKind::Completed);
    }
    let cols = 24;

    let projection = build_expanded_styled_interruptible::<fn() -> bool>(
        &entries,
        &details,
        cols,
        SummaryStyle::default(),
        Styles::default(),
        None,
    )
    .expect("expanded projection");
    let mut bytes = override_bytes(&projection.entry_actions[0]).to_vec();
    bytes.push(b'\n');
    bytes.extend_from_slice(override_bytes(&projection.entry_actions[1]));
    assert!(!contains(&bytes, "\u{2026}".as_bytes()));

    let painted = PaintedRows::new(&bytes, cols);
    assert_eq!(painted.cell(1, 1).codepoint, '\u{25cf}');
    let first_child = painted.row_starting_with(2, '\u{251c}').expect("first child row");
    let last_child = painted
        .row_starting_with(first_child + 1, '\u{2514}')
        .expect("last child row");
    assert!(first_child > 2, "the header wraps before the first child");
    assert!(last_child > first_child + 1 && last_child < painted.rows);

    for row in first_child + 1..last_child {
        let rail = painted.cell(row, 1);
        assert_eq!(rail.codepoint, '\u{2502}');
        assert_eq!(rail.style.fg, trogonai_harness_terminal::engine::color::Color::Default);
        let before_wrap = painted.last_content_cell(row - 1);
        assert_ne!(
            before_wrap.style.fg,
            trogonai_harness_terminal::engine::color::Color::Default
        );
        assert_eq!(painted.cell(row, 3).style.fg, before_wrap.style.fg);
    }
    for row in last_child + 1..=painted.rows {
        assert_eq!(painted.cell(row, 1).codepoint, ' ');
        assert_eq!(painted.cell(row, 2).codepoint, ' ');
        assert_ne!(painted.cell(row, 3).codepoint, ' ');
    }

    assert_eq!(
        painted.tree_text(first_child, last_child - 1),
        without_spaces(&format!("Ran {first_command}"))
    );
    assert_eq!(
        painted.tree_text(last_child, painted.rows),
        without_spaces(&format!("Ran {last_command}"))
    );
}

#[test]
fn expanded_group_headers_wrap_instead_of_clipping() {
    let entries = [
        raw(1, "\u{25cf} Read a.rs\n", RawEntryClass::ToolStatus),
        raw(2, "\u{25cf} Ran cargo build\n", RawEntryClass::ToolStatus),
    ];
    let mut details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(2, "shell", ToolActivityKind::Command),
    ];
    details[1].outcome = Some(ToolOutcomeKind::Failed);

    let projection = build_expanded_styled_interruptible::<fn() -> bool>(
        &entries,
        &details,
        16,
        SummaryStyle::default(),
        Styles::default(),
        None,
    )
    .expect("expanded projection");
    let bytes = override_bytes(&projection.entry_actions[0]);
    assert!(!contains(bytes, "\u{2026}".as_bytes()));
    let painted = PaintedRows::new(bytes, 16);
    let first_child = painted.row_starting_with(2, '\u{251c}').expect("first child row");
    assert!(first_child > 2);
    assert!(painted.tree_text(1, first_child - 1).contains("failed"));
    for row in 2..first_child {
        assert_eq!(painted.cell(row, 1).codepoint, ' ');
    }
}

#[test]
fn compact_group_rows_still_clip_at_narrow_widths() {
    let entries = [
        raw(1, "\u{25cf} Read a.rs\n", RawEntryClass::ToolStatus),
        raw(
            2,
            "\u{25cf} Searched a deliberately long query that reaches COMPACT_TAIL\n",
            RawEntryClass::ToolStatus,
        ),
    ];
    let details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(2, "grep", ToolActivityKind::Read),
    ];

    let projection = build(&entries, &details, 24);
    let bytes = override_bytes(&projection.entry_actions[0]);
    assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 2);
    assert!(contains(bytes, "\u{2026}".as_bytes()));
    assert!(!contains(bytes, b"COMPACT_TAIL"));
}

#[test]
fn command_reprojection_rejects_a_record_carrying_a_different_command() {
    let entries = [raw(
        1,
        "\u{25cf} Ran\x1b[0m \x1b[38;5;245mprintf alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-...\x1b[0m\n",
        RawEntryClass::ToolStatus,
    )];
    let mut details = [detail(1, "shell", ToolActivityKind::Command)];
    details[0].command_display = Some("zig build test --release".to_owned());
    details[0].command_action_label = Some("Ran".to_owned());
    details[0].outcome = Some(ToolOutcomeKind::Completed);
    details[0].command_process_presentation = Some(CommandProcessOutcome::Exited { code: 0 });
    let projection = build(&entries, &details, 240);
    let bytes = override_bytes(&projection.entry_actions[0]);
    assert!(bytes.windows(3).any(|window| window == b"..."));
    assert!(!bytes.windows(9).any(|window| window == b"zig build"));
}

#[test]
fn command_reprojection_keeps_the_rows_own_label_across_lifecycle_states() {
    let command = format!("printf {}", "alpha-beta-gamma-delta-".repeat(8));
    let frozen_tail = "printf alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-delta-alpha-beta-gamma-";
    let full = "alpha-beta-gamma-delta-".repeat(5);
    for (index, (label, outcome, stored_action)) in [
        ("Running", None, "Ran"),
        ("Ran", Some(ToolOutcomeKind::Completed), "Ran"),
        ("Exited 1", Some(ToolOutcomeKind::Completed), "Ran"),
        ("Failed", Some(ToolOutcomeKind::Failed), "Observed"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = u32::try_from(index + 1).expect("a small id");
        let bytes = format!("\u{25cf} {label}\x1b[0m \x1b[38;5;245m{frozen_tail}...\x1b[0m\n");
        let entries = [raw(id, &bytes, RawEntryClass::ToolStatus)];
        let mut details = [detail(id, "shell", ToolActivityKind::Command)];
        details[0].command_display = Some(command.clone());
        details[0].command_action_label = Some(stored_action.to_owned());
        details[0].outcome = outcome;

        let projection = build(&entries, &details, 240);
        let row = String::from_utf8(override_bytes(&projection.entry_actions[0]).to_vec()).expect("a row is text");
        assert!(!row.contains("..."), "{label}: {row}");
        assert!(row.contains(&full), "{label}: {row}");
        assert!(row.contains(&format!("\n\u{2514} {label} ")), "{label}: {row}");
    }
}

#[test]
fn a_command_tail_must_be_long_enough_to_prove_identity() {
    assert!(command_tail_match(b"Ran zig build test --release", b"zig build test --release --verbose").is_some());
    assert!(command_tail_match(b"Ran head -6; echo done", b"git status").is_none());
    assert!(command_tail_match(b"Ran x", b"x").is_none());
    assert!(command_tail_match(b"", b"anything").is_none());
}

#[test]
fn fallback_dispositions_precede_terminal_outcomes() {
    let entries = [
        raw(1, "first", RawEntryClass::ToolStatus),
        raw(2, "second", RawEntryClass::ToolStatus),
    ];
    let mut details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(2, "edit_file", ToolActivityKind::Edit),
    ];
    details[0].fallback_disposition = Some(ToolFallbackDisposition::CompletionUnreported);
    details[0].outcome = Some(ToolOutcomeKind::Failed);
    details[1].fallback_disposition = Some(ToolFallbackDisposition::NotExecuted);
    details[1].outcome = Some(ToolOutcomeKind::Denied);
    let projection = build(&entries, &details, 120);
    let header = override_bytes(&projection.entry_actions[0]);
    assert!(header.windows(12).any(|window| window == b"1 unreported"));
    assert!(header.windows(14).any(|window| window == b"1 not executed"));
    assert!(!header.windows(8).any(|window| window == b"1 failed"));
    assert!(!header.windows(8).any(|window| window == b"1 denied"));
}

#[test]
fn compact_groups_hide_attached_output_until_visible_prose() {
    let entries = [
        raw(1, "command", RawEntryClass::ToolStatus),
        raw(2, "output", RawEntryClass::CommandOutput),
        raw(3, "diff", RawEntryClass::DiffBlock),
        TranscriptEntry::AssistantTurn {
            inline_hidden: false,
            id: 4,
            created_at_ms: 0,
            segments: AssistantTurnSegments {
                text: b"visible".to_vec(),
            },
        },
        raw(5, "orphan diff", RawEntryClass::DiffBlock),
    ];
    let details = [detail(1, "run_command", ToolActivityKind::Command)];
    let projection = build(&entries, &details, 120);
    assert_eq!(projection.entry_actions[1], ProjectionAction::Hide);
    assert_eq!(projection.entry_actions[2], ProjectionAction::Hide);
    assert_eq!(projection.entry_actions[3], ProjectionAction::Keep);
    assert_eq!(projection.entry_actions[4], ProjectionAction::Keep);
}

#[test]
fn visible_assistant_prose_splits_groups_but_silent_entries_do_not() {
    let entries = [
        raw(1, "read", RawEntryClass::ToolStatus),
        TranscriptEntry::AssistantTurn {
            inline_hidden: false,
            id: 2,
            created_at_ms: 0,
            segments: AssistantTurnSegments::default(),
        },
        raw(3, "edit", RawEntryClass::ToolStatus),
        TranscriptEntry::AssistantTurn {
            inline_hidden: false,
            id: 4,
            created_at_ms: 0,
            segments: AssistantTurnSegments {
                text: b"message".to_vec(),
            },
        },
        raw(5, "command", RawEntryClass::ToolStatus),
    ];
    let details = [
        detail(1, "read_file", ToolActivityKind::Read),
        detail(3, "edit_file", ToolActivityKind::Edit),
        detail(5, "run_command", ToolActivityKind::Command),
    ];
    let projection = build(&entries, &details, 120);
    assert_eq!(projection.entry_actions[1], ProjectionAction::Keep);
    assert_eq!(projection.entry_actions[2], ProjectionAction::Hide);
    assert_eq!(projection.entry_actions[3], ProjectionAction::Keep);
    assert!(matches!(projection.entry_actions[4], ProjectionAction::Override { .. }));
}

#[test]
fn presentation_group_sorts_children_by_creation_identity_across_prose() {
    let group = ToolPresentationGroupId::new(TurnId::new(7), StepId::new(11));
    let entries = [
        raw(3, "\u{25cf} Running second", RawEntryClass::ToolStatus),
        TranscriptEntry::AssistantTurn {
            inline_hidden: false,
            id: 2,
            created_at_ms: 0,
            segments: AssistantTurnSegments {
                text: b"provider bridge".to_vec(),
            },
        },
        raw(1, "\u{25cf} Running first", RawEntryClass::ToolStatus),
    ];
    let mut details = [
        detail(1, "run_command", ToolActivityKind::Command),
        detail(3, "run_command", ToolActivityKind::Command),
    ];
    details[0].presentation_group_id = Some(group);
    details[1].presentation_group_id = Some(group);
    let projection = build(&entries, &details, 120);
    assert_eq!(
            override_bytes(&projection.entry_actions[0]),
            "\u{25cf} 2 tool calls \u{b7} 2 commands\n\u{251c} Running \x1b[38;5;252mfirst\x1b[39m\n\u{2514} Running \x1b[38;5;252msecond\x1b[39m"
                .as_bytes()
        );
    assert_eq!(projection.entry_actions[1], ProjectionAction::Keep);
    assert_eq!(projection.entry_actions[2], ProjectionAction::Hide);
}

#[test]
fn expanded_relationships_materialize_at_multiple_widths() {
    let entries = [raw(1, "Listed .", RawEntryClass::ToolStatus)];
    let details = [detail(1, "list_files", ToolActivityKind::List)];
    let relationships =
        build_expanded_relationships_interruptible::<fn() -> bool>(&entries, &details, None).expect("relationships");
    let style = SummaryStyle {
        marker_style: b"<marker>",
        text_style: b"<secondary>",
        reset_style: b"<reset>",
    };
    let narrow =
        materialize_expanded_relationships_range_interruptible::<fn() -> bool>(&relationships, 0, 2, style, None)
            .expect("narrow");
    let wide =
        materialize_expanded_relationships_range_interruptible::<fn() -> bool>(&relationships, 0, 80, style, None)
            .expect("wide");
    assert_eq!(
        override_bytes(&wide.entry_actions[0]),
        b"<marker>\xe2\x97\x8f<reset> <secondary>1 tool call \xc2\xb7 1 list<reset>\n\xe2\x94\x94 Listed ."
    );
    assert!(override_bytes(&narrow.entry_actions[0]).contains(&b'\n'));
}

#[test]
fn projection_replaces_suffix_by_ownership_transfer() {
    let mut projection = Projection {
        entry_actions: vec![ProjectionAction::Keep, ProjectionAction::Hide],
    };
    let mut suffix = Projection {
        entry_actions: vec![ProjectionAction::Override {
            kind: TranscriptBlockKind::ToolStatus,
            bytes: b"new".to_vec(),
            line_provenance: Vec::new(),
        }],
    };
    projection.replace_suffix(1, &mut suffix);
    assert_eq!(projection.entry_actions.len(), 2);
    assert!(suffix.entry_actions.is_empty());
    assert_eq!(override_bytes(&projection.entry_actions[1]), b"new");
}

#[test]
fn relationship_build_retries_cleanly_after_cancellation() {
    let entries = (0..5_000)
        .map(|index| raw(index + 1, "retained\n", RawEntryClass::UnknownRaw))
        .collect::<Vec<_>>();
    let mut checkpoint = BuildCheckpoint::init(|| true);
    assert_eq!(
        build_expanded_relationships_interruptible(&entries, &[], Some(&mut checkpoint)),
        Err(BuildCheckpointError::InputPending)
    );
    let retry = build_expanded_relationships_interruptible::<fn() -> bool>(&entries, &[], None).expect("retry");
    assert_eq!(retry.entry_actions.len(), entries.len());
    assert_eq!(retry.entry_actions[0], ProjectionAction::Keep);
}

#[test]
fn indexed_detail_lookups_remain_linear_for_tool_heavy_groups() {
    let entries = (1..=2_000)
        .map(|id| raw(id, "tool", RawEntryClass::ToolStatus))
        .collect::<Vec<_>>();
    let details = (1..=2_000)
        .map(|id| detail(id, "read_file", ToolActivityKind::Read))
        .collect::<Vec<_>>();
    let mut stats = BuildStats::default();
    let projection = build_with_stats(&entries, &details, 120, &mut stats);
    assert_eq!(projection.entry_actions.len(), entries.len());
    assert!(stats.detail_lookups <= entries.len() * 3);
}

#[test]
fn incremental_rebuild_uses_transcript_order_for_ordinary_append() {
    let entries = [
        raw(2, "second\n", RawEntryClass::UnknownRaw),
        raw(3, "third\n", RawEntryClass::UnknownRaw),
        raw(1, "repositioned\n", RawEntryClass::UnknownRaw),
    ];
    assert_eq!(incremental_rebuild_start(&entries, &[], 2), Some(2));
}
