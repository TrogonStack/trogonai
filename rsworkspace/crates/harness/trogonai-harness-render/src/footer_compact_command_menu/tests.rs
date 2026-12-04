use trogonai_harness_config::Snapshot;

use super::*;
use crate::footer_render_input::{StatuslineMenuProjection, WorkspaceMenuProjection};

fn theme() -> RenderTheme {
    RenderTheme::default()
}

#[test]
fn compact_status_line_menu_renders_toggled_items_without_choose_copy() {
    let projection = CompactCommandMenuProjection::Statusline(StatuslineMenuProjection {
        active: true,
        selected_index: 0,
        snapshot: Snapshot {
            statusline_context: false,
            statusline_session: true,
            statusline_workspace: false,
            ..Snapshot::default()
        },
    });
    let rows = desired_row_count(&projection, 80);
    assert_eq!(rows, 6);
    let header = compose_compact_command_menu_row(&theme(), &projection, 0, rows, 80);
    assert!(header.contains("Status line"));
    assert!(!header.contains("Choose"));
    let workspace = compose_compact_command_menu_row(&theme(), &projection, 4, rows, 80);
    assert!(workspace.contains("Workspace"));
    assert!(workspace.contains("off"));
    let context = compose_compact_command_menu_row(&theme(), &projection, 2, rows, 80);
    assert!(context.contains("Context"));
    assert!(context.contains("off"));
    let session = compose_compact_command_menu_row(&theme(), &projection, 3, rows, 80);
    assert!(session.contains("Session"));
    assert!(session.contains("on"));
    let plan = compose_compact_command_menu_row(&theme(), &projection, 5, rows, 80);
    assert!(plan.contains("Plan limits"));
    assert!(plan.contains("off"));
}

#[test]
fn compact_status_line_menu_anchors_options_and_prioritizes_selected_tiny_row() {
    let projection = CompactCommandMenuProjection::Statusline(StatuslineMenuProjection {
        active: true,
        selected_index: 2,
        snapshot: Snapshot {
            statusline_context: false,
            statusline_session: true,
            statusline_workspace: false,
            ..Snapshot::default()
        },
    });
    let tiny = compose_compact_command_menu_row(&theme(), &projection, 0, 1, 80);
    assert!(tiny.contains("Workspace"));
    assert!(!tiny.contains("Status line"));
    let medium = compose_compact_command_menu_row(&theme(), &projection, 2, 5, 80);
    let wide = compose_compact_command_menu_row(&theme(), &projection, 2, 5, 180);
    let medium_option = medium.find("off").expect("option");
    let wide_option = wide.find("off").expect("option");
    // Options line up after the widest label, "Plan limits".
    let expected_column = 2 + visible_width("Plan limits") + 4;
    assert_eq!(expected_column, visible_width_ignoring_ansi(&medium[..medium_option]));
    assert_eq!(expected_column, visible_width_ignoring_ansi(&wide[..wide_option]));
}

#[test]
fn workspace_menu_keeps_paths_and_status_on_width_safe_rows() {
    let workspace = WorkspaceMenuProjection {
        active: true,
        selected_row: 0,
        primary_directory: "/Homes/example/Developer/Trogonai",
        saved_suppressed: false,
        entries: &[],
    };
    let projection = CompactCommandMenuProjection::Workspace(workspace);
    let primary = compose_compact_command_menu_row(&theme(), &projection, 2, 6, 120);
    assert!(primary.contains("Primary"));
    assert!(primary.contains("/Homes/example/Developer/Trogonai"));
    let entry = compose_workspace_action_row(
        &theme(),
        "/Homes/example/Developer/Trogonai/docs",
        "Active · Saved",
        true,
        Some(40),
        120,
    );
    assert!(!entry.contains('\n'));
    assert!(entry.contains("Trogonai/do"));
    assert!(entry.contains("Active · Saved"));
    assert!(visible_width_ignoring_ansi(&entry) <= 120);
}

#[test]
fn workspace_menu_anchors_metadata_and_prioritizes_selected_tiny_action() {
    let workspace = WorkspaceMenuProjection {
        active: true,
        selected_row: 0,
        primary_directory: "/workspace",
        saved_suppressed: false,
        entries: &[],
    };
    let projection = CompactCommandMenuProjection::Workspace(workspace);
    let header = compose_compact_command_menu_row(&theme(), &projection, 0, 6, 80);
    assert!(header.contains("Workspace"));
    assert!(!header.contains("Workspace:"));
    let expected_column = 2 + visible_width("/this/is/a/much-longer-path") + 4;
    let medium = compose_workspace_action_row(
        &theme(),
        "/this/is/a/much-longer-path",
        "Active · Saved",
        true,
        Some(expected_column),
        80,
    );
    let wide = compose_workspace_action_row(
        &theme(),
        "/this/is/a/much-longer-path",
        "Active · Saved",
        true,
        Some(expected_column),
        180,
    );
    let medium_status = medium.find("Active · Saved").expect("status");
    let wide_status = wide.find("Active · Saved").expect("status");
    assert_eq!(expected_column, visible_width_ignoring_ansi(&medium[..medium_status]));
    assert_eq!(expected_column, visible_width_ignoring_ansi(&wide[..wide_status]));
}

#[test]
fn workspace_menu_keeps_launch_only_roots_visible_but_not_selectable() {
    let launch_only = compose_workspace_action_row(
        &theme(),
        "/tmp/launch-only",
        "Active · Launch only",
        false,
        Some(40),
        80,
    );
    assert!(launch_only.contains("Launch only"));
    assert!(!launch_only.contains('❯'));
    let saved = compose_workspace_action_row(&theme(), "/tmp/saved", "Active · Saved", true, Some(40), 80);
    assert!(saved.contains("❯ /tmp/saved"));
}

#[test]
fn compact_command_menu_rows_stay_single_line_and_width_safe() {
    let projection = CompactCommandMenuProjection::Statusline(StatuslineMenuProjection {
        active: true,
        selected_index: 0,
        snapshot: Snapshot::default(),
    });
    for width in [1_u16, 4, 18] {
        let row = compose_compact_command_menu_row(&theme(), &projection, 2, 4, width);
        assert!(!row.contains('\n'));
        assert!(visible_width_ignoring_ansi(&row) <= usize::from(width));
    }
}
