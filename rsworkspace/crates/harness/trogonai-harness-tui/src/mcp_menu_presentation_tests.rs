use trogonai_harness_mcp::health::CapabilityCounts;
use trogonai_harness_terminal::engine::Grid;

use super::*;

#[test]
fn one_line_menu_labels_collapse_multiline_prose_without_changing_the_source() {
    let label = "Question\nfor\tworkspace\x1b[2J";
    let row = compose_text_row(label, 80, "", 0);

    assert!(row.contains("Question for workspace\\x1b[2J"));
    assert!(!row.contains('\n'));
    assert_eq!(label, "Question\nfor\tworkspace\x1b[2J");
}

fn test_projection<'a>() -> McpMenuProjection<'a> {
    McpMenuProjection {
        state: McpMenuState {
            active: true,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn mcp_menu_empty_server_state_is_compact_and_actionable() {
    let theme = RenderTheme::default();
    let projection = test_projection();
    let rows = menu_row_count(&projection, 100, 20);
    assert_eq!(rows, 3);

    let header = compose_mcp_menu_row(&theme, &projection, 0, 100, rows);
    assert!(header.contains("MCP 0"));
    assert!(header.contains("[Servers]"));

    let empty = compose_mcp_menu_row(&theme, &projection, 2, 100, rows);
    assert!(empty.contains("No MCP servers configured."));
}

#[test]
fn mcp_menu_rows_stay_within_narrow_terminal_width() {
    let theme = RenderTheme::default();
    let projection = test_projection();
    let rows = menu_row_count(&projection, 24, 4);
    for row_index in 0..rows {
        let row = compose_mcp_menu_row(&theme, &projection, row_index, 24, rows);
        assert!(visible_width_ignoring_ansi(&row) <= 24);
    }
}

#[test]
fn mcp_menu_catalog_text_cannot_inject_terminal_control_sequences() {
    let theme = RenderTheme::default();
    let tools = ["mcp_bad\x1b]0;owned\x07"];
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Tools,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        tools: &tools,
        ..Default::default()
    };
    let rows = menu_row_count(&projection, 100, 10);
    let row = compose_mcp_menu_row(&theme, &projection, 2, 100, rows);
    assert!(!row.contains("\x1b]0;owned"));
    assert!(row.contains("\\x1b"));
}

#[test]
fn mcp_menu_catalog_names_read_on_one_line() {
    let theme = RenderTheme::default();
    let tools = ["mcp_multi\nline\tname"];
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Tools,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        tools: &tools,
        ..Default::default()
    };
    let rows = menu_row_count(&projection, 100, 10);
    let row = compose_mcp_menu_row(&theme, &projection, 2, 100, rows);
    assert!(row.contains("mcp_multi line name"), "{row:?}");
    assert!(!row.contains("\\x0a"));
    assert!(!row.contains('\n'));
}

#[test]
fn a_multi_line_resource_preview_shows_its_content_on_one_line_after_the_heading() {
    let theme = RenderTheme::default();
    let preview = trogonai_harness_mcp::menu_preview::MenuPreview::new(
        trogonai_harness_mcp::menu_preview::PreviewSource::Resource,
        "line one\n\nline two\x1b]0;owned\x07",
    );
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Resources,
            screen: McpMenuScreen::Preview,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        preview: Some(preview.display()),
        ..Default::default()
    };
    let rows = menu_row_count(&projection, 100, 10);
    let body: Vec<String> = (2..rows)
        .map(|row| compose_mcp_menu_row(&theme, &projection, row, 100, rows))
        .collect();

    assert!(body[0].contains("MCP resource · untrusted content"), "{body:?}");
    let content: Vec<&String> = body.iter().filter(|row| row.contains("line one")).collect();
    assert_eq!(content.len(), 1, "{body:?}");
    assert!(content[0].contains("line one line two\\x1b]0;owned\\x07"));
    assert!(body.iter().all(|row| !row.contains("\x1b]0;owned")));
}

#[test]
fn mcp_menu_keeps_selection_visible_when_the_terminal_has_one_body_row() {
    let theme = RenderTheme::default();
    let tools = ["tool-0", "tool-1", "tool-2", "tool-3", "tool-4", "r-tool"];
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Tools,
            selected_index: 5,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        tools: &tools,
        ..Default::default()
    };
    let rows = menu_row_count(&projection, 40, 3);
    assert_eq!(rows, 3);
    let row = compose_mcp_menu_row(&theme, &projection, 2, 40, rows);
    assert!(row.contains("r-tool"));
}

#[test]
fn mcp_preview_wraps_one_long_logical_line_across_terminal_rows() {
    let theme = RenderTheme::default();
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Tools,
            screen: McpMenuScreen::Preview,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        preview: Some("0123456789abcdefghijkl"),
        ..Default::default()
    };
    let rows = menu_row_count(&projection, 12, 10);
    assert_eq!(rows, 5);

    let first = compose_mcp_menu_row(&theme, &projection, 2, 12, rows);
    assert!(first.contains("0123456789"));
    assert!(!first.contains('…'));

    let second = compose_mcp_menu_row(&theme, &projection, 3, 12, rows);
    assert!(second.contains("abcdefghij"));

    let third = compose_mcp_menu_row(&theme, &projection, 4, 12, rows);
    assert!(third.contains("kl"));
}

#[test]
fn mcp_preview_keeps_fitting_words_intact_across_visual_rows() {
    let text = "alpha documentation beta";
    assert_eq!(preview_visual_row(text, 0, 16), Some("alpha"));
    assert_eq!(preview_visual_row(text, 1, 16), Some("documentation"));
    assert_eq!(preview_visual_row(text, 2, 16), Some("beta"));
}

#[test]
fn mcp_preview_renders_from_its_vertical_window_offset() {
    let theme = RenderTheme::default();
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Tools,
            screen: McpMenuScreen::Preview,
            window_start: 2,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        preview: Some("0000000000111111111122222222223333333333"),
        ..Default::default()
    };
    let rows = menu_row_count(&projection, 12, 4);
    assert_eq!(rows, 4);
    let first = compose_mcp_menu_row(&theme, &projection, 2, 12, rows);
    assert!(first.contains("2222222222"));
}

#[test]
fn mcp_preview_row_count_matches_wide_character_wrapping() {
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            section: McpMenuSection::Tools,
            screen: McpMenuScreen::Preview,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        preview: Some("界界界界"),
        ..Default::default()
    };
    assert_eq!(menu_row_count(&projection, 5, 10), 6);
}

fn expect_mcp_menu_vt_contains(
    theme: &RenderTheme,
    projection: &McpMenuProjection<'_>,
    width: u16,
    row_budget: u16,
    needles: &[&str],
) {
    let rows = menu_row_count(projection, width, row_budget);
    assert!(rows > 0);
    let mut grid = Grid::new(width, rows).expect("valid grid");
    for row_index in 0..rows {
        let row = compose_mcp_menu_row(theme, projection, row_index, width, rows);
        let cursor = format!("\x1b[{};1H", row_index + 1);
        grid.feed(cursor.as_bytes()).expect("cursor sequence");
        grid.feed(row.as_bytes()).expect("row bytes");
    }
    let mut frame = String::new();
    for row_number in 1..=rows {
        if row_number > 1 {
            frame.push('\n');
        }
        grid.row_text_trimmed(row_number, &mut frame);
    }
    for needle in needles {
        assert!(
            frame.contains(needle),
            "expected frame to contain {needle:?}, got {frame:?}"
        );
    }
}

#[test]
fn mcp_menu_every_screen_and_section_renders_through_the_vt() {
    let theme = RenderTheme::default();
    let width = 100;
    let server = McpMenuServerRow {
        configured_name: "fixture".to_owned(),
        source: ConfigSource::Profile,
        required: false,
        transport: McpTransport::Stdio,
        protocol_version: Some("2025-06-18".to_owned()),
        connection: ConnectionState::Ready,
        authentication: AuthenticationState::Authenticated,
        counts: CapabilityCounts {
            tools: Some(2),
            resources: Some(3),
            resource_templates: Some(1),
            prompts: Some(4),
        },
        ..Default::default()
    };
    let servers = [server.clone()];
    let tools = ["mcp_fixture_echo"];
    let arguments = [McpMenuArgumentField {
        name: "topic",
        required: true,
        value: "",
    }];

    let mut projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        servers: &servers,
        tools: &tools,
        ..Default::default()
    };
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["MCP 1", "[Servers]", "fixture", "Ready", "stdio · Profile"],
    );

    let configuration_issues = [
        ConfigurationIssue {
            message: ".mcp.json server 'broken' is missing MISSING_COMMAND in field command".to_owned(),
        },
        ConfigurationIssue {
            message: ".mcp.json server 'other' is invalid".to_owned(),
        },
    ];
    projection.configuration_issues = &configuration_issues;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &[
            "MCP 1",
            "fixture",
            "2 project MCP configuration errors",
            "trogonai-agent mcp list",
            ".mcp.json server 'broken'",
        ],
    );
    projection.configuration_issues = &[];

    let mut unauthenticated = server.clone();
    unauthenticated.transport = McpTransport::Http;
    unauthenticated.authentication = AuthenticationState::Required;
    let auth_servers = [unauthenticated];
    projection.servers = &auth_servers;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["Needs authentication  HTTP"],
    );
    let mut switched_off = auth_servers[0].clone();
    switched_off.connection = ConnectionState::Disabled;
    let disabled_servers = [switched_off];
    projection.servers = &disabled_servers;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["Disabled              HTTP"],
    );
    projection.servers = &servers;

    let mut independently_reloading = [server.clone(), server.clone()];
    independently_reloading[0].reloading = true;
    independently_reloading[1].configured_name = "other".to_owned();
    projection.servers = &independently_reloading;
    projection.state.load_state = McpMenuLoadState::Loading;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["Reloading", "Ready", "other"],
    );
    projection.servers = &servers;
    projection.state.load_state = McpMenuLoadState::Ready;

    projection.state.screen = McpMenuScreen::Details;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &[
            "Server",
            "fixture",
            "Protocol",
            "2025-06-18",
            "Status",
            "Tools",
            "Capabilities",
            "resources=3",
        ],
    );

    projection.state = McpMenuState {
        active: true,
        section: McpMenuSection::Tools,
        load_state: McpMenuLoadState::Ready,
        ..Default::default()
    };
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["[Tools]", "mcp_fixture_echo", "Tool"],
    );

    projection.state.section = McpMenuSection::Resources;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["[Resources]", "No MCP resources available."],
    );

    projection.state.section = McpMenuSection::Prompts;
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["[Prompts]", "No MCP prompts available."],
    );

    projection.state = McpMenuState {
        active: true,
        section: McpMenuSection::Resources,
        screen: McpMenuScreen::Preview,
        load_state: McpMenuLoadState::Ready,
        ..Default::default()
    };
    projection.preview = Some("MCP resource · untrusted content\n\nRESOURCE_TEXT: preserve this preview");
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        32,
        6,
        &[
            "[Resources]",
            "MCP resource",
            "untrusted",
            "content",
            "RESOURCE_TEXT: preserve this",
        ],
    );

    projection.state = McpMenuState {
        active: true,
        screen: McpMenuScreen::Add,
        load_state: McpMenuLoadState::Ready,
        ..Default::default()
    };
    projection.preview = None;
    projection.add_draft = "fixture";
    projection.add_target = "/usr/bin/env";
    projection.add_arguments = "node fixture.mjs";
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &[
            "Transport",
            "Local",
            "> Name",
            "fixture",
            "Command",
            "Arguments",
            "Scope",
            "Profile",
        ],
    );

    projection.state = McpMenuState {
        active: true,
        section: McpMenuSection::Prompts,
        screen: McpMenuScreen::Arguments,
        load_state: McpMenuLoadState::Ready,
        ..Default::default()
    };
    projection.arguments = &arguments;
    projection.argument_draft = "alpha";
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["[Prompts]", "> topic *", "alpha"],
    );

    projection.state = McpMenuState {
        active: true,
        screen: McpMenuScreen::Info,
        load_state: McpMenuLoadState::Ready,
        ..Default::default()
    };
    projection.arguments = &[];
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &[
            "Profile config",
            "~/.trogonai-agent/mcp.json",
            "Project config",
            "<workspace>/.mcp.json",
        ],
    );

    projection.state = McpMenuState {
        active: true,
        screen: McpMenuScreen::Confirm,
        load_state: McpMenuLoadState::Ready,
        confirmation_action: Some(McpMenuAction::Logout),
        ..Default::default()
    };
    expect_mcp_menu_vt_contains(
        &theme,
        &projection,
        width,
        MAX_INLINE_ROWS,
        &["Log out of this MCP server? press enter to confirm."],
    );
}

#[test]
fn a_configuration_issue_cannot_drive_the_terminal_or_spill_past_its_row() {
    let theme = RenderTheme::default();
    let issues = [ConfigurationIssue {
        message: "server 'x\x1b[2J'\nis invalid and this sentence goes on for a very long time".to_owned(),
    }];
    let row = compose_configuration_issue_row(&theme, &issues, 90);
    let visible = row
        .strip_prefix(&*theme.warning_style)
        .and_then(|rest| rest.strip_suffix(RESET_STYLE))
        .expect("the row is wrapped in the warning style");
    assert!(!visible.contains('\x1b'), "{visible:?}");
    assert!(!visible.contains('\n'), "{visible:?}");
    assert!(
        visible.starts_with("  1 project MCP configuration error. "),
        "{visible:?}"
    );
    assert!(visible_width_ignoring_ansi(visible) <= 90, "{visible:?}");

    let narrow = compose_configuration_issue_row(&theme, &issues, 20);
    assert!(visible_width_ignoring_ansi(&narrow) <= 20, "{narrow:?}");
}

#[test]
fn native_menu_state_projects_into_the_presentation_state() {
    let mut native = trogonai_harness_mcp::menu_state::State::default();
    let _ = trogonai_harness_mcp::menu_state::apply(&mut native, trogonai_harness_mcp::menu_state::Event::Open(2));

    let state = McpMenuState::from(&native);

    assert!(state.active);
    assert_eq!(state.section, McpMenuSection::Servers);
    assert_eq!(state.screen, McpMenuScreen::Browse);
    assert_eq!(state.load_state, McpMenuLoadState::Ready);
    assert_eq!(state.query_text(), "");
}

#[test]
fn composed_rows_report_mixed_configuration_without_leaking_terminal_controls() {
    let theme = RenderTheme::default();
    let servers = [McpMenuServerRow {
        configured_name: "docs".to_owned(),
        ..Default::default()
    }];
    let configuration_issues = [ConfigurationIssue {
        message: ".mcp.json server 'broken' is invalid\x1b]0;owned\x07".to_owned(),
    }];
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            load_state: McpMenuLoadState::Ready,
            ..Default::default()
        },
        servers: &servers,
        configuration_issues: &configuration_issues,
        ..Default::default()
    };

    let rows = compose_mcp_menu_rows(&theme, &projection, 100, inline_row_budget(30));

    let text = rows.join("\n");
    assert!(text.contains("1 project MCP configuration error"), "{text:?}");
    assert!(text.contains("trogonai-agent mcp list"), "{text:?}");
    assert!(text.contains(".mcp.json server 'broken'"), "{text:?}");
    assert!(text.contains("docs"), "{text:?}");
    assert!(!text.contains("\x1b]0;owned"), "{text:?}");
}

#[test]
fn composed_rows_for_an_empty_configuration_fit_a_short_terminal() {
    let theme = RenderTheme::default();
    let projection = test_projection();

    let rows = compose_mcp_menu_rows(&theme, &projection, 80, inline_row_budget(6));

    assert_eq!(rows.len(), 3);
    assert!(rows[2].contains("No MCP servers configured."));
    assert!(compose_mcp_menu_rows(&theme, &projection, 80, inline_row_budget(3)).is_empty());
}

fn row_named(name: &str, connection: ConnectionState) -> McpMenuServerRow {
    McpMenuServerRow {
        configured_name: name.to_owned(),
        connection,
        ..Default::default()
    }
}

fn frame_of(projection: &McpMenuProjection<'_>, width: u16, budget: u16) -> Vec<String> {
    let theme = RenderTheme::default();
    let rows = menu_row_count(projection, width, budget);
    let mut grid = Grid::new(width, rows).expect("valid grid");
    for row_index in 0..rows {
        let row = compose_mcp_menu_row(&theme, projection, row_index, width, rows);
        grid.feed(format!("\x1b[{};1H", row_index + 1).as_bytes())
            .expect("cursor sequence");
        grid.feed(row.as_bytes()).expect("row bytes");
    }
    (1..=rows)
        .map(|row_number| {
            let mut text = String::new();
            grid.row_text_trimmed(row_number, &mut text);
            text
        })
        .collect()
}

fn grouped_servers() -> [McpMenuServerRow; 4] {
    [
        row_named("context7", ConnectionState::Ready),
        row_named("docs", ConnectionState::Ready),
        row_named("linear", ConnectionState::Failed),
        row_named("zed", ConnectionState::Failed),
    ]
}

fn browse(servers: &[McpMenuServerRow], selected: usize) -> McpMenuProjection<'_> {
    McpMenuProjection {
        state: McpMenuState {
            active: true,
            load_state: McpMenuLoadState::Ready,
            selected_index: selected,
            selected_server_index: selected,
            ..Default::default()
        },
        servers,
        attention_start: Some(2),
        ..Default::default()
    }
}

#[test]
fn the_server_list_sets_failing_servers_apart_under_a_heading() {
    let servers = grouped_servers();
    let frame = frame_of(&browse(&servers, 0), 100, MAX_INLINE_ROWS);
    let lines: Vec<&str> = frame
        .iter()
        .map(|line| line.split_whitespace().next().unwrap_or(""))
        .collect();
    assert_eq!(lines, ["MCP", "", "context7", "docs", "", "Needs", "linear", "zed"]);
    assert!(frame[5].contains("Needs attention 2"), "{frame:?}");
}

#[test]
fn a_list_of_only_failing_servers_has_the_heading_without_a_gap() {
    let servers = [row_named("a", ConnectionState::Failed)];
    let mut projection = browse(&servers, 0);
    projection.attention_start = Some(0);
    let frame = frame_of(&projection, 100, MAX_INLINE_ROWS);
    assert!(frame[2].contains("Needs attention 1"), "{frame:?}");
    assert!(frame[3].starts_with("  a") || frame[3].contains('a'), "{frame:?}");
    assert_eq!(frame.len(), 4);
}

#[test]
fn a_list_without_failing_servers_has_no_heading() {
    let servers = [row_named("a", ConnectionState::Ready)];
    let mut projection = browse(&servers, 0);
    projection.attention_start = None;
    let frame = frame_of(&projection, 100, MAX_INLINE_ROWS);
    assert!(!frame.iter().any(|line| line.contains("Needs attention")));
    assert_eq!(frame.len(), 3);
}

#[test]
fn a_long_list_scrolls_to_a_selection_below_the_heading() {
    let servers: Vec<McpMenuServerRow> = (0..14)
        .map(|index| {
            row_named(
                &format!("srv{index:02}"),
                if index < 8 {
                    ConnectionState::Ready
                } else {
                    ConnectionState::Failed
                },
            )
        })
        .collect();
    let mut projection = browse(&servers, 13);
    projection.attention_start = Some(8);
    let frame = frame_of(&projection, 100, MAX_INLINE_ROWS);
    assert_eq!(frame.len(), usize::from(MAX_INLINE_ROWS));
    assert!(frame.last().unwrap().contains("srv13"), "{frame:?}");
}

fn details_projection<'a>(servers: &'a [McpMenuServerRow], state: McpMenuState) -> McpMenuProjection<'a> {
    McpMenuProjection {
        state: McpMenuState {
            active: true,
            load_state: McpMenuLoadState::Ready,
            ..state
        },
        servers,
        ..Default::default()
    }
}

fn profile_server() -> McpMenuServerRow {
    McpMenuServerRow {
        configured_name: "web".to_owned(),
        protocol_version: Some("2025-11-25".to_owned()),
        connection: ConnectionState::Ready,
        counts: CapabilityCounts {
            tools: Some(3),
            ..Default::default()
        },
        choices: vec![McpMenuAction::Logout, McpMenuAction::Remove],
        ..Default::default()
    }
}

#[test]
fn a_servers_screen_lists_status_protocol_and_the_tool_count() {
    let servers = [profile_server()];
    let projection = details_projection(
        &servers,
        McpMenuState {
            screen: McpMenuScreen::Details,
            ..Default::default()
        },
    );
    let frame = frame_of(&projection, 100, MAX_INLINE_ROWS).join("\n");
    assert!(frame.contains("Status"), "{frame}");
    assert!(frame.contains("Protocol"), "{frame}");
    assert!(frame.contains("2025-11-25"), "{frame}");
    assert!(frame.contains("Tools               3"), "{frame}");
    assert!(frame.contains("Log out"), "{frame}");
    assert!(!frame.contains("above"), "{frame}");
}

#[test]
fn a_servers_screen_that_does_not_fit_counts_only_what_is_below() {
    let servers = [profile_server()];
    let projection = details_projection(
        &servers,
        McpMenuState {
            screen: McpMenuScreen::Details,
            ..Default::default()
        },
    );
    let frame = frame_of(&projection, 100, 6);
    assert_eq!(frame.len(), 6);
    assert!(frame.last().unwrap().contains("6 more below"), "{frame:?}");
    assert!(!frame.iter().any(|line| line.contains("above")));
}

fn question_projection(servers: &[McpMenuServerRow], answer: McpMenuAnswer) -> McpMenuProjection<'_> {
    details_projection(
        servers,
        McpMenuState {
            screen: McpMenuScreen::Confirm,
            confirmation_action: Some(McpMenuAction::Remove),
            confirmation_answer: answer,
            ..Default::default()
        },
    )
}

#[test]
fn remove_asks_on_its_own_row_at_the_same_size_with_yes_bright() {
    let servers = [profile_server()];
    let theme = RenderTheme::default();
    let details = details_projection(
        &servers,
        McpMenuState {
            screen: McpMenuScreen::Details,
            ..Default::default()
        },
    );
    let asked = question_projection(&servers, McpMenuAnswer::Yes);
    assert_eq!(
        menu_row_count(&asked, 100, MAX_INLINE_ROWS),
        menu_row_count(&details, 100, MAX_INLINE_ROWS)
    );
    let frame = frame_of(&asked, 100, MAX_INLINE_ROWS);
    assert!(
        frame
            .iter()
            .any(|line| line.contains("› Remove web from ~/.trogonai-agent/mcp.json?   yes  no")),
        "{frame:?}"
    );
    assert!(frame.iter().any(|line| line.trim() == "Log out"));
    let rows = menu_row_count(&asked, 100, MAX_INLINE_ROWS);
    let question = (0..rows)
        .map(|index| compose_mcp_menu_row(&theme, &asked, index, 100, rows))
        .find(|row| row.contains("Remove web"))
        .unwrap();
    let answers = format!(
        "{}yes{RESET_STYLE}  {}no{RESET_STYLE}",
        theme.selected_completion_style, theme.dim_style
    );
    assert!(question.ends_with(&answers), "{question:?}");
}

#[test]
fn choosing_no_brightens_no_and_dims_yes() {
    let servers = [profile_server()];
    let theme = RenderTheme::default();
    let asked = question_projection(&servers, McpMenuAnswer::No);
    let rows = menu_row_count(&asked, 100, MAX_INLINE_ROWS);
    let question = (0..rows)
        .map(|index| compose_mcp_menu_row(&theme, &asked, index, 100, rows))
        .find(|row| row.contains("Remove web"))
        .unwrap();
    let answers = format!(
        "{}yes{RESET_STYLE}  {}no{RESET_STYLE}",
        theme.dim_style, theme.selected_completion_style
    );
    assert!(question.ends_with(&answers), "{question:?}");
}

#[test]
fn a_server_name_of_any_bytes_stays_inert_on_the_question_row() {
    let mut server = profile_server();
    server.configured_name = "x\x1b[2Jy".to_owned();
    let servers = [server];
    let theme = RenderTheme::default();
    let asked = question_projection(&servers, McpMenuAnswer::Yes);
    let rows = menu_row_count(&asked, 100, MAX_INLINE_ROWS);
    let question = (0..rows)
        .map(|index| compose_mcp_menu_row(&theme, &asked, index, 100, rows))
        .find(|row| row.contains("Remove x"))
        .unwrap();
    assert!(!question.contains("\x1b[2J"));
}

#[test]
fn an_approval_keeps_a_screen_of_its_own() {
    let servers = [profile_server()];
    let projection = details_projection(
        &servers,
        McpMenuState {
            screen: McpMenuScreen::Confirm,
            confirmation_action: Some(McpMenuAction::TrustApproveAll),
            ..Default::default()
        },
    );
    assert_eq!(menu_row_count(&projection, 100, MAX_INLINE_ROWS), 3);
}

#[test]
fn the_projection_carries_the_native_answer() {
    let native = trogonai_harness_mcp::menu_state::State {
        confirmation_answer: trogonai_harness_mcp::menu_state::ConfirmationAnswer::No,
        ..Default::default()
    };
    assert_eq!(McpMenuState::from(&native).confirmation_answer, McpMenuAnswer::No);
}
