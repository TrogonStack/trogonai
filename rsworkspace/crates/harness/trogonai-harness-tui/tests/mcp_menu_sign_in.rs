//! Selected MCP sign-in links retain their exact target within the footer budget.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_mcp::contract::{ConfigSource, McpTransport};
use trogonai_harness_mcp::health::{AuthenticationState, ConnectionState};
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_render_input::{McpMenuRows, RenderContext};
use trogonai_harness_render::footer_surface_frame::{
    FooterFramePaintTrace, SurfaceFooterComposerInput, SurfaceFooterReservation, SurfaceFooterShell,
    commit_surface_footer_frame, prepare_surface_footer_frame_with_reservation,
};
use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::paint_plan::FrameInvalidationSet;
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_tui::mcp_menu_presentation::{
    McpMenuProjection, McpMenuScreen, McpMenuServerRow, McpMenuSignIn, McpMenuState, compose_mcp_menu_rows,
};

const TARGET: &str = "https://issuer.test/authorize?client_id=fixture&state=unchanged%20bytes&scope=tools";
const LABEL: &str = "Open the sign-in page";

fn server() -> McpMenuServerRow {
    McpMenuServerRow {
        configured_name: "api".to_owned(),
        source: ConfigSource::Profile,
        required: false,
        transport: McpTransport::Http,
        protocol_version: None,
        connection: ConnectionState::Connecting,
        reloading: false,
        workspace_admission: None,
        authentication: AuthenticationState::Required,
        counts: Default::default(),
        failure: None,
        choices: Vec::new(),
    }
}

fn capture(rows: &[String], width: u16, target: &str) -> (String, String) {
    let mut visible = String::new();
    let mut linked = String::new();
    for row in rows {
        let mut grid = Grid::new(width + 1, 2).unwrap();
        grid.feed(row.as_bytes()).unwrap();
        grid.feed(b"!").unwrap();
        let mut saw_sentinel = false;
        for col in 1..=width + 1 {
            let cell = grid.cell_at(1, col).unwrap();
            if cell.codepoint == '!' {
                saw_sentinel = true;
                assert_eq!(cell.style.hyperlink_id, 0, "each row closes its link");
                assert!(!cell.style.flags.underline, "each row closes its underline");
            } else if col <= width {
                visible.push(cell.codepoint);
            }
            if cell.style.hyperlink_id != 0 {
                assert!(cell.style.flags.underline);
                assert_eq!(grid.hyperlink_url(cell.style.hyperlink_id), Some(target.as_bytes()));
                linked.push(cell.codepoint);
            }
        }
        assert!(saw_sentinel, "row exceeds its physical width: {row:?}");
        visible.push('\n');
    }
    (visible, linked)
}

#[test]
fn a_selected_pending_server_exposes_one_concise_exact_target_link() {
    let servers = [server()];
    for width in [80, 48, 24] {
        let projection = McpMenuProjection {
            state: McpMenuState {
                active: true,
                screen: McpMenuScreen::Details,
                ..Default::default()
            },
            servers: &servers,
            sign_in: Some(McpMenuSignIn {
                server_name: "api",
                source: ConfigSource::Profile,
                url: Some(TARGET),
            }),
            ..Default::default()
        };
        let rows = compose_mcp_menu_rows(&RenderTheme::default(), &projection, width, 12);
        let (visible, linked) = capture(&rows, width, TARGET);
        assert!(visible.contains("Signing in"), "width={width}: {visible}");
        assert_eq!(linked, LABEL, "width={width}: {visible}");
        assert!(
            !visible.contains("/authorize?"),
            "compact rows hide the raw query: {visible}"
        );
        assert!(rows.len() <= 12);
    }
}

#[test]
fn discovery_waiting_and_other_authorities_do_not_invent_a_link() {
    let servers = [server()];
    for (name, source, waiting) in [
        ("api", ConfigSource::Profile, true),
        ("other", ConfigSource::Profile, false),
        ("api", ConfigSource::Workspace, false),
    ] {
        let projection = McpMenuProjection {
            state: McpMenuState {
                active: true,
                screen: McpMenuScreen::Details,
                ..Default::default()
            },
            servers: &servers,
            sign_in: Some(McpMenuSignIn {
                server_name: name,
                source,
                url: None,
            }),
            ..Default::default()
        };
        let rows = compose_mcp_menu_rows(&RenderTheme::default(), &projection, 80, 12);
        let (visible, linked) = capture(&rows, 80, TARGET);
        assert_eq!(visible.contains("Signing in"), waiting, "{visible}");
        assert!(linked.is_empty());
    }
}

#[test]
fn narrow_rows_keep_safe_address_pieces_and_short_panels_stay_bounded() {
    let servers = [server()];
    for width in [22, 9, 3, 1] {
        let mut represented = String::new();
        for start in 0..TARGET.len() + 16 {
            let projection = McpMenuProjection {
                state: McpMenuState {
                    active: true,
                    screen: McpMenuScreen::Details,
                    window_start: start,
                    ..Default::default()
                },
                servers: &servers,
                sign_in: Some(McpMenuSignIn {
                    server_name: "api",
                    source: ConfigSource::Profile,
                    url: Some(TARGET),
                }),
                ..Default::default()
            };
            let rows = compose_mcp_menu_rows(&RenderTheme::default(), &projection, width, 1);
            let (_, linked) = capture(&rows, width, TARGET);
            represented.push_str(&linked);
            assert!(rows.len() <= 1);
        }
        assert!(represented.contains(TARGET), "width={width}, pieces={represented}");
    }
    for target in [
        "https://issuer.test/a b",
        "https://issuer.test/\x1b[2J\x07",
        "https://issuer.test/é",
        "",
        "javascript:alert(1)",
    ] {
        for width in [80, 22, 1] {
            let projection = McpMenuProjection {
                state: McpMenuState {
                    active: true,
                    screen: McpMenuScreen::Details,
                    ..Default::default()
                },
                servers: &servers,
                sign_in: Some(McpMenuSignIn {
                    server_name: "api",
                    source: ConfigSource::Profile,
                    url: Some(target),
                }),
                ..Default::default()
            };
            let rows = compose_mcp_menu_rows(&RenderTheme::default(), &projection, width, 3);
            let (_, linked) = capture(&rows, width, TARGET);
            assert!(linked.is_empty(), "unsafe targets stay inert: {target:?}");
            assert!(!rows.iter().any(|row| row.contains("\x1b[2J") || row.contains('\x07')));
            assert!(rows.len() <= 3);
        }
    }
}

#[test]
fn waiting_menu_resize_preserves_the_short_footer_divider_and_hint() {
    let servers = [server()];
    let projection = McpMenuProjection {
        state: McpMenuState {
            active: true,
            screen: McpMenuScreen::Details,
            ..Default::default()
        },
        servers: &servers,
        sign_in: Some(McpMenuSignIn {
            server_name: "api",
            source: ConfigSource::Profile,
            url: Some(TARGET),
        }),
        ..Default::default()
    };
    let mut runtime = TranscriptRuntime::default();
    let mut viewport = FooterViewport::default();
    let mut trace = FooterFramePaintTrace::default();
    for cols in [80, 48, 24, 22, 80] {
        runtime.layout = trogonai_harness_types::Layout::from_size(8, cols, 4).unwrap();
        let rows = compose_mcp_menu_rows(
            &RenderTheme::default(),
            &projection,
            cols,
            trogonai_harness_tui::mcp_menu_presentation::inline_row_budget(8),
        );
        let ctx = RenderContext {
            mcp_menu: McpMenuRows { rows: &rows },
            ..Default::default()
        };
        let mut shell = SurfaceFooterShell {
            runtime: &mut runtime,
            footer_viewport: &mut viewport,
            footer_trace: &mut trace,
        };
        let mut frame = prepare_surface_footer_frame_with_reservation(
            &mut shell,
            &mut false,
            None,
            &ctx,
            SurfaceFooterComposerInput::default(),
            SurfaceFooterReservation {
                precomputed: true,
                ..Default::default()
            },
            FrameInvalidationSet::empty(),
        )
        .unwrap();
        assert_eq!(frame.paint.footer.bottom_divider, 7, "width {cols}");
        assert_eq!(frame.paint.footer.hint, 8, "width {cols}");
        let mut grid = Grid::new(cols, 8).unwrap();
        for row in &frame.composed.rows {
            assert!((1..=8).contains(&row.row));
            grid.feed(format!("\x1b[{};1H", row.row).as_bytes()).unwrap();
            grid.feed(&row.text).unwrap();
        }
        let line = |row| {
            (1..=cols)
                .map(|col| grid.cell_at(row, col).unwrap().codepoint)
                .collect::<String>()
        };
        assert_eq!(line(7), "─".repeat(usize::from(cols)));
        assert!(line(8).contains("esc"), "width {cols}: {}", line(8));
        assert!((1..=6).any(|row| line(row).contains("Signing in")), "width {cols}");
        commit_surface_footer_frame(&mut shell, &mut frame, None);
    }
}
