use super::*;
use AuthenticationState as Auth;
use ConnectionState as Conn;

fn named(name: &str) -> ServerSnapshot {
    ServerSnapshot {
        configured_name: name.to_owned(),
        ..ServerSnapshot::default()
    }
}

#[test]
fn required_health_blocks_while_optional_health_degrades() {
    let mut servers = vec![ServerSnapshot {
        connection: ConnectionState::Failed,
        ..ServerSnapshot::default()
    }];
    assert_eq!(startup_decision(&servers), StartupDecision::Degraded);
    servers[0].required = true;
    assert_eq!(startup_decision(&servers), StartupDecision::Blocked);
    assert!(!publish_candidate(&servers));
}

#[test]
fn a_disabled_server_only_blocks_when_somebody_required_it() {
    let disabled = ServerSnapshot {
        connection: ConnectionState::Disabled,
        ..ServerSnapshot::default()
    };
    assert_eq!(
        startup_decision(std::slice::from_ref(&disabled)),
        StartupDecision::Ready
    );
    assert_eq!(
        startup_decision(&[ServerSnapshot {
            required: true,
            ..disabled
        }]),
        StartupDecision::Blocked
    );
    assert_eq!(startup_decision(&[]), StartupDecision::Ready);
    assert!(publish_candidate(&[]));
    assert!(publish_candidate_for_decision(StartupDecision::Degraded));
    assert!(publish_candidate_for_decision(StartupDecision::Ready));
}

#[test]
fn health_decisions_distinguish_lazy_capabilities_and_listener_acknowledgement() {
    assert_eq!(capability_count(true, false, 0), None);
    assert_eq!(capability_count(false, false, 0), Some(0));
    assert_eq!(capability_count(false, true, 7), Some(0));
    assert_eq!(capability_count(true, true, 7), Some(7));

    let cases = [
        (SubscriptionObservation::default(), SubscriptionState::Unavailable),
        (
            SubscriptionObservation {
                present: true,
                unsupported: true,
                ..SubscriptionObservation::default()
            },
            SubscriptionState::Unsupported,
        ),
        (
            SubscriptionObservation {
                present: true,
                finished: true,
                ..SubscriptionObservation::default()
            },
            SubscriptionState::Stopped,
        ),
        (
            SubscriptionObservation {
                present: true,
                ..SubscriptionObservation::default()
            },
            SubscriptionState::Active,
        ),
        (
            SubscriptionObservation {
                present: true,
                requires_acknowledgement: true,
                ..SubscriptionObservation::default()
            },
            SubscriptionState::Starting,
        ),
        (
            SubscriptionObservation {
                present: true,
                requires_acknowledgement: true,
                acknowledged: true,
                ..SubscriptionObservation::default()
            },
            SubscriptionState::Active,
        ),
    ];
    for (observation, expected) in cases {
        assert_eq!(subscription_state_for(observation), expected, "{observation:?}");
    }
}

#[test]
fn health_derives_failed_connections_from_transport_state() {
    assert_eq!(
        observed_connection(ConnectionState::Ready, Some(false)),
        ConnectionState::Failed
    );
    assert_eq!(
        observed_connection(ConnectionState::Ready, Some(true)),
        ConnectionState::Ready
    );
    assert_eq!(
        observed_connection(ConnectionState::Ready, None),
        ConnectionState::Ready
    );
    assert_eq!(
        observed_connection(ConnectionState::Connecting, Some(false)),
        ConnectionState::Connecting
    );
    assert_eq!(retry_delay(Some(1_250), 1_000), Some(250));
    assert_eq!(retry_delay(Some(900), 1_000), Some(0));
    assert_eq!(retry_delay(None, 1_000), None);
}

#[test]
fn health_rendering_includes_complete_typed_state_without_secret_bearing_configuration() {
    let snapshot = Snapshot {
        captured_at_ms: 200,
        servers: vec![ServerSnapshot {
            configured_name: "server\\u001b[31m".to_owned(),
            identity_name: Some("server\\u001b[31m".to_owned()),
            negotiated_name: Some("fixture".to_owned()),
            negotiated_version: Some("1.2.3".to_owned()),
            protocol_version: Some("2026-07-28".to_owned()),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            required: true,
            transport: McpTransport::Http,
            connection: ConnectionState::Failed,
            authentication: AuthenticationState::Required,
            counts: CapabilityCounts {
                tools: Some(2),
                resources: Some(3),
                resource_templates: Some(4),
                prompts: Some(5),
            },
            cache_freshness: CacheFreshness::FailedRefresh,
            subscription: SubscriptionState::Stopped,
            runtime_generation: 7,
            catalog_generation: 9,
            retry_attempt: 2,
            retry_in_ms: Some(123),
            last_successful_discovery_ms: Some(100),
            failure: Some("Authentication is required; run /mcp auth <name> --open.".to_owned()),
            ..ServerSnapshot::default()
        }],
        ..Snapshot::default()
    };

    let output = render(&snapshot);
    for expected in [
        "source=profile",
        "scope=profile",
        "policy=required",
        "transport=http",
        "state=failed",
        "auth=required",
        "tools=2 resources=3 templates=4 prompts=5",
        "MCP health (1 server)",
        "retry_attempt=2 retry_in_ms=123 discovery=completed",
    ] {
        assert!(output.contains(expected), "{expected} in {output}");
    }
    for forbidden in [
        "captured_at_ms",
        "runtime_generation",
        "catalog_generation",
        "Authorization",
        "https://",
    ] {
        assert!(!output.contains(forbidden), "{forbidden} in {output}");
    }
}

#[test]
fn an_empty_listing_says_so_rather_than_rendering_a_header() {
    assert_eq!(render(&Snapshot::default()), "No MCP servers configured.\n");
}

#[test]
fn what_is_not_known_yet_renders_as_unknown_rather_than_as_nothing() {
    let snapshot = Snapshot {
        captured_at_ms: 0,
        servers: vec![named("bare")],
        ..Snapshot::default()
    };
    let output = render(&snapshot);
    assert!(output.contains("MCP health (1 server):\n"));
    assert!(output.contains("  bare source=profile scope=profile policy=optional transport=stdio state=disconnected auth=none status=unavailable\n"));
    assert!(output.contains("    negotiated_name=unavailable negotiated_version=unavailable protocol=unavailable\n"));
    assert!(output.contains(
            "    tools=unknown resources=unknown templates=unknown prompts=unknown cache=unavailable subscription=unavailable\n"
        ));
    assert!(output.contains("    retry_attempt=0 retry_in_ms=none discovery=pending\n"));
    assert!(!output.contains("failure="));
}

#[test]
fn compact_health_summary_reports_actionable_aggregate_state() {
    assert_eq!(
        render_summary(&Snapshot::default()),
        "MCP: no servers configured. Use /mcp add <name> <command> [args...]."
    );

    let snapshot = Snapshot {
        captured_at_ms: 0,
        servers: vec![
            ServerSnapshot {
                connection: ConnectionState::Ready,
                ..named("ready")
            },
            ServerSnapshot {
                connection: ConnectionState::Connecting,
                ..named("loading")
            },
            ServerSnapshot {
                connection: ConnectionState::Failed,
                authentication: AuthenticationState::Required,
                ..named("plain")
            },
            ServerSnapshot {
                connection: ConnectionState::Failed,
                ..named("broken")
            },
        ],
        ..Snapshot::default()
    };
    assert_eq!(
        render_summary(&snapshot),
        "MCP: 4 servers \u{2014} 1 ready, 1 connecting, 1 needs auth, 1 failed. Run /mcp auth plain --open. Use /mcp list for details."
    );
}

#[test]
fn a_summary_with_nobody_to_authenticate_suggests_no_command() {
    let snapshot = Snapshot {
        captured_at_ms: 0,
        servers: vec![ServerSnapshot {
            connection: ConnectionState::Ready,
            ..named("only")
        }],
        ..Snapshot::default()
    };
    assert_eq!(
        render_summary(&snapshot),
        "MCP: 1 server \u{2014} 1 ready, 0 connecting, 0 needs auth, 0 failed. Use /mcp list for details."
    );
}

#[test]
fn compact_health_summary_names_pending_workspace_servers() {
    let snapshot = Snapshot {
        captured_at_ms: 0,
        servers: vec![
            ServerSnapshot {
                configured_name: "docs".to_owned(),
                source: ConfigSource::Workspace,
                scope: ConfigScope::Workspace,
                workspace_admission: Some(WorkspaceAdmission::Pending),
                ..ServerSnapshot::default()
            },
            ServerSnapshot {
                configured_name: "db".to_owned(),
                source: ConfigSource::Workspace,
                scope: ConfigScope::Workspace,
                workspace_admission: Some(WorkspaceAdmission::Pending),
                ..ServerSnapshot::default()
            },
            ServerSnapshot {
                configured_name: "approved".to_owned(),
                source: ConfigSource::Workspace,
                scope: ConfigScope::Workspace,
                workspace_admission: Some(WorkspaceAdmission::Approved),
                ..ServerSnapshot::default()
            },
        ],
        ..Snapshot::default()
    };
    let summary = render_summary(&snapshot);
    assert!(summary.contains("Pending approval: docs, db."));
    assert!(!summary.contains("Pending approval: approved"));
}

#[test]
fn health_equality_compares_values_and_ignores_capture_time() {
    let left = Snapshot {
        captured_at_ms: 1,
        servers: vec![ServerSnapshot {
            configured_name: "plain".to_owned(),
            identity_name: Some("plain".to_owned()),
            ..ServerSnapshot::default()
        }],
        ..Snapshot::default()
    };
    let mut right = Snapshot {
        captured_at_ms: 200,
        servers: vec![ServerSnapshot {
            configured_name: "plain".to_owned(),
            identity_name: Some("plain".to_owned()),
            ..ServerSnapshot::default()
        }],
        ..Snapshot::default()
    };
    assert!(same_state(&left, &right));
    right.servers[0].reloading = true;
    assert!(!same_state(&left, &right));
    right.servers[0].reloading = false;
    right.servers[0].connection = ConnectionState::Failed;
    assert!(!same_state(&left, &right));
}

#[test]
fn inspect_local_config_unavailable_returns_an_empty_snapshot() {
    let inspection = inspect_local_config_unavailable("/tmp/workspace");
    assert_eq!(inspection.profile_diagnostic, ProfileConfigDiagnostic::Clear);
    assert!(inspection.snapshot.servers.is_empty());
    assert!(inspection.snapshot.configuration_issues.is_empty());
    assert!(inspection.inspection_error.is_none());
}

#[test]
fn configuration_issues_render_beside_live_health() {
    let snapshot = Snapshot {
        captured_at_ms: 0,
        servers: vec![],
        configuration_issues: vec![ConfigurationIssue {
            message: "broken entry".to_owned(),
        }],
    };
    let output = render(&snapshot);
    assert!(output.contains("Project MCP configuration errors:\n"));
    assert!(output.contains("  broken entry\n"));
}

#[test]
fn one_precedence_classifies_every_server() {
    let cases = [
        (Conn::Ready, Auth::None, false, ServerStatus::Ready),
        (Conn::Connecting, Auth::None, false, ServerStatus::Connecting),
        (Conn::Failed, Auth::None, false, ServerStatus::Failed),
        (Conn::Disconnected, Auth::None, false, ServerStatus::Unavailable),
        (Conn::Disconnected, Auth::None, true, ServerStatus::OnDemand),
        (Conn::Failed, Auth::Required, false, ServerStatus::NeedsAuth),
        (Conn::Disconnected, Auth::Required, false, ServerStatus::NeedsAuth),
        (Conn::Connecting, Auth::Required, false, ServerStatus::NeedsAuth),
        (Conn::Ready, Auth::Required, false, ServerStatus::NeedsAuth),
        (Conn::Disabled, Auth::None, false, ServerStatus::Disabled),
        (Conn::Disabled, Auth::Required, false, ServerStatus::Disabled),
        (Conn::Failed, Auth::Authenticated, false, ServerStatus::Failed),
    ];
    for (connection, authentication, on_demand, expected) in cases {
        assert_eq!(
            ServerStatus::classify(connection, authentication, on_demand),
            expected,
            "{connection:?} {authentication:?} {on_demand}"
        );
    }
}

fn snapshot_of(required: bool, connection: ConnectionState, authentication: AuthenticationState) -> ServerSnapshot {
    ServerSnapshot {
        configured_name: "docs".to_owned(),
        required,
        connection,
        authentication,
        ..ServerSnapshot::default()
    }
}

#[test]
fn a_server_asking_for_credentials_holds_up_startup_like_any_other_problem() {
    assert_eq!(
        startup_decision(&[snapshot_of(true, Conn::Failed, Auth::Required)]),
        StartupDecision::Blocked
    );
    assert_eq!(
        startup_decision(&[snapshot_of(true, Conn::Ready, Auth::Required)]),
        StartupDecision::Blocked
    );
    assert_eq!(
        startup_decision(&[snapshot_of(false, Conn::Ready, Auth::Required)]),
        StartupDecision::Degraded
    );
    assert_eq!(
        startup_decision(&[
            snapshot_of(true, Conn::Ready, Auth::Authenticated),
            snapshot_of(false, Conn::Failed, Auth::Required),
        ]),
        StartupDecision::Degraded
    );
    assert_eq!(
        startup_decision(&[snapshot_of(false, Conn::Disabled, Auth::Required)]),
        StartupDecision::Ready
    );
}

#[test]
fn the_listing_and_summary_agree_on_a_ready_server_asking_for_credentials() {
    let snapshot = Snapshot {
        servers: vec![snapshot_of(
            false,
            ConnectionState::Ready,
            AuthenticationState::Required,
        )],
        ..Snapshot::default()
    };
    assert!(render(&snapshot).contains("state=ready auth=required status=needs_auth"));
    let summary = render_summary(&snapshot);
    assert!(summary.contains("0 ready"), "{summary}");
    assert!(summary.contains("1 needs auth"), "{summary}");
    assert!(summary.contains("Run /mcp auth docs --open."), "{summary}");
}

#[test]
fn the_summary_cannot_be_made_to_drive_the_terminal_by_a_server_name() {
    let mut server = snapshot_of(false, ConnectionState::Failed, AuthenticationState::Required);
    server.configured_name = "docs\u{1b}[2J".to_owned();
    let summary = render_summary(&Snapshot {
        servers: vec![server],
        ..Snapshot::default()
    });
    assert!(!summary.contains('\u{1b}'), "{summary}");
}

#[test]
fn a_settled_startup_names_who_needs_someone_and_is_quiet_otherwise() {
    let healthy = Snapshot {
        servers: vec![snapshot_of(false, ConnectionState::Ready, AuthenticationState::None)],
        ..Snapshot::default()
    };
    assert_eq!(render_startup_notice(&healthy), None);

    let mut linear = snapshot_of(false, ConnectionState::Failed, AuthenticationState::Required);
    linear.configured_name = "linear".to_owned();
    let mut down = snapshot_of(false, ConnectionState::Failed, AuthenticationState::None);
    down.configured_name = "down".to_owned();
    assert_eq!(
        render_startup_notice(&Snapshot {
            servers: vec![linear, down.clone()],
            ..Snapshot::default()
        })
        .as_deref(),
        Some(
            "MCP startup: 2 servers need attention, 1 needs authentication, 1 failed. Run /mcp auth linear --open. Use /mcp list for details."
        )
    );
    assert_eq!(
        render_startup_notice(&Snapshot {
            servers: vec![down],
            ..Snapshot::default()
        })
        .as_deref(),
        Some("MCP startup: 1 server needs attention, 1 failed. Use /mcp list for details.")
    );
}

#[test]
fn the_startup_notice_cannot_be_made_to_drive_the_terminal_by_a_server_name() {
    let mut server = snapshot_of(false, ConnectionState::Ready, AuthenticationState::Required);
    server.configured_name = "docs\u{1b}[2J".to_owned();
    let notice = render_startup_notice(&Snapshot {
        servers: vec![server],
        ..Snapshot::default()
    })
    .expect("a server asking for credentials needs attention");
    assert!(!notice.contains('\u{1b}'), "{notice}");
}
