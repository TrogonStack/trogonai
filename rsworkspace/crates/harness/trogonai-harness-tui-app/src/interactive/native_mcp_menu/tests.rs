//! Tests for the native MCP menu.

use super::*;
use trogonai_harness_mcp::health::{AuthenticationState, ConnectionState, ServerSnapshot, Snapshot};

fn server(name: &str, connection: ConnectionState) -> ServerSnapshot {
    ServerSnapshot {
        configured_name: name.to_owned(),
        connection,
        authentication: AuthenticationState::None,
        ..ServerSnapshot::default()
    }
}

#[test]
fn the_list_shows_grouped_servers_and_the_selection_maps_to_the_right_one() {
    let health = Snapshot {
        servers: vec![
            server("zed", ConnectionState::Failed),
            server("beta", ConnectionState::Ready),
            server("alpha", ConnectionState::Ready),
        ],
        ..Snapshot::default()
    };
    let view = NativeMcpMenuView::default();
    let (names, attention_start) = view.with_projection(McpMenuState::default(), &health, |projection| {
        (
            projection
                .servers
                .iter()
                .map(|row| row.configured_name.clone())
                .collect::<Vec<_>>(),
            projection.attention_start,
        )
    });
    assert_eq!(names, ["alpha", "beta", "zed"]);
    assert_eq!(attention_start, Some(2));
    assert_eq!(NativeMcpMenuView::snapshot_index(&health, 0), Some(2));
    assert_eq!(NativeMcpMenuView::snapshot_index(&health, 2), Some(0));
    assert_eq!(NativeMcpMenuView::snapshot_index(&health, 3), None);
}

#[test]
fn a_waiting_link_is_only_projected_for_its_selected_live_authority() {
    let authority = trogonai_harness_mcp::server_runtime::server::ServerAuthority::default();
    let mut profile = server("api", ConnectionState::Connecting);
    profile.source = trogonai_harness_mcp::contract::ConfigSource::Profile;
    let mut workspace = profile.clone();
    workspace.source = trogonai_harness_mcp::contract::ConfigSource::Workspace;
    let health = Snapshot {
        servers: vec![workspace, profile],
        ..Default::default()
    };
    let mut view = NativeMcpMenuView {
        sign_in: Some(super::super::native_mcp_authentication::SignInSnapshot {
            server_name: "api".to_owned(),
            source: trogonai_harness_mcp::contract::ConfigSource::Profile,
            authority: authority.clone(),
            url: Some(std::sync::Arc::from("https://issuer.test/original")),
        }),
        ..Default::default()
    };
    for selected in 0..2 {
        let state = McpMenuState {
            active: true,
            screen: trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details,
            selected_server_index: selected,
            ..Default::default()
        };
        view.with_projection(state.clone(), &health, |projection| {
            let selected = projection.selected_server().unwrap();
            assert_eq!(
                projection.sign_in.is_some(),
                selected.source == trogonai_harness_mcp::contract::ConfigSource::Profile
            );
        });
    }
    let details = McpMenuState {
        active: true,
        screen: trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details,
        ..Default::default()
    };
    let leased_health = Snapshot::default();
    view.details_target = Some(health.servers[1].clone());
    view.details_authority = Some(authority.clone());
    view.with_projection(details.clone(), &leased_health, |projection| {
        assert!(projection.sign_in.is_some());
        assert!(projection.selected_server().is_some());
    });
    view.details_authority = Some(Default::default());
    view.with_projection(details.clone(), &leased_health, |projection| {
        assert!(projection.sign_in.is_none());
        assert!(projection.selected_server().is_none());
    });
    view.details_authority = Some(authority.clone());
    authority.retire();
    view.with_projection(details, &leased_health, |projection| {
        assert!(projection.sign_in.is_none());
        assert!(projection.selected_server().is_none());
    });
    for selected in 0..2 {
        let state = McpMenuState {
            active: true,
            screen: trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details,
            selected_server_index: selected,
            ..Default::default()
        };
        view.with_projection(state, &health, |projection| assert!(projection.sign_in.is_none()));
    }
}
