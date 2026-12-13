use super::*;
use crate::feature_cache::{CacheKey, CacheScope, Capability, Freshness};

fn metadata(freshness: Freshness, expires_at_ms: u64) -> SnapshotMetadata {
    SnapshotMetadata {
        key: CacheKey {
            server_identity: [0; 32],
            protocol_version: [0; 32],
            capability: Capability::ToolsList,
            normalized_arguments: [0; 32],
            private_auth_identity: None,
        },
        connection_generation: 1,
        catalog_generation: 1,
        fetched_at_ms: 0,
        expires_at_ms,
        scope: CacheScope::Public,
        freshness,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0; 32],
        subscription: None,
    }
}

#[test]
fn a_server_with_nothing_cached_reports_nothing_cached() {
    let catalogs = CatalogMetadata::default();
    assert_eq!(
        catalogs.aggregate_cache_freshness(0, false),
        CacheFreshness::Unavailable
    );
}

#[test]
fn the_worst_of_the_four_is_what_gets_reported() {
    let catalogs = CatalogMetadata {
        tools: Some(metadata(Freshness::Fresh, 100)),
        resources: Some(metadata(Freshness::FailedRefresh, 100)),
        resource_templates: Some(metadata(Freshness::Fresh, 100)),
        prompts: None,
    };
    assert_eq!(
        catalogs.aggregate_cache_freshness(0, false),
        CacheFreshness::FailedRefresh
    );
}

#[test]
fn a_catalog_that_was_never_fetched_does_not_drag_the_answer_down() {
    let catalogs = CatalogMetadata {
        tools: Some(metadata(Freshness::Fresh, 100)),
        ..CatalogMetadata::default()
    };
    assert_eq!(catalogs.aggregate_cache_freshness(0, false), CacheFreshness::Fresh);
}

#[test]
fn an_invalidation_makes_every_cached_catalog_stale() {
    let catalogs = CatalogMetadata {
        tools: Some(metadata(Freshness::Fresh, 100)),
        prompts: Some(metadata(Freshness::Fresh, 100)),
        ..CatalogMetadata::default()
    };
    assert_eq!(catalogs.aggregate_cache_freshness(0, true), CacheFreshness::Stale);
}

#[test]
fn a_catalog_past_its_lifetime_is_stale() {
    let catalogs = CatalogMetadata {
        tools: Some(metadata(Freshness::Fresh, 100)),
        ..CatalogMetadata::default()
    };
    assert_eq!(catalogs.aggregate_cache_freshness(100, false), CacheFreshness::Stale);
}

#[test]
fn restarts_and_refreshes_are_counted_against_the_same_attempt() {
    let catalogs = CatalogMetadata {
        tools: Some(SnapshotMetadata {
            refresh_attempt: 2,
            ..metadata(Freshness::FailedRefresh, 0)
        }),
        ..CatalogMetadata::default()
    };
    assert_eq!(catalogs.aggregate_retry_attempt(5), 5);
    assert_eq!(catalogs.aggregate_retry_attempt(1), 2);
}

#[test]
fn the_soonest_scheduled_retry_is_the_one_reported() {
    let catalogs = CatalogMetadata {
        tools: Some(SnapshotMetadata {
            retry_at_ms: 900,
            ..metadata(Freshness::FailedRefresh, 0)
        }),
        prompts: Some(SnapshotMetadata {
            retry_at_ms: 400,
            ..metadata(Freshness::FailedRefresh, 0)
        }),
        ..CatalogMetadata::default()
    };
    assert_eq!(catalogs.aggregate_next_retry(), Some(400));
}

#[test]
fn an_unscheduled_retry_is_not_a_retry_right_now() {
    let catalogs = CatalogMetadata {
        tools: Some(metadata(Freshness::Fresh, 0)),
        prompts: Some(SnapshotMetadata {
            retry_at_ms: 400,
            ..metadata(Freshness::FailedRefresh, 0)
        }),
        ..CatalogMetadata::default()
    };
    assert_eq!(catalogs.aggregate_next_retry(), Some(400));
    assert_eq!(CatalogMetadata::default().aggregate_next_retry(), None);
}

#[test]
fn a_required_server_that_is_switched_off_is_the_first_thing_to_say() {
    assert_eq!(
        health_failure_for_state(
            facts(true, false),
            ConnectionState::Disabled,
            AuthenticationState::Required,
            "docs"
        ),
        Some("Enable this required server or mark it optional.".to_owned()),
    );
}

#[test]
fn an_optional_server_that_is_switched_off_is_nothing_to_report() {
    assert_eq!(
        health_failure_for_state(
            facts(false, false),
            ConnectionState::Disabled,
            AuthenticationState::None,
            "docs"
        ),
        None,
    );
}

#[test]
fn authentication_outranks_a_failed_connection() {
    assert_eq!(
            health_failure_for_state(
            facts(false, false), ConnectionState::Failed, AuthenticationState::Required, "docs"),
            Some(
                "Authentication is required or the saved credentials lack access; run /mcp auth docs --open and check server permissions."
                    .to_owned()
            ),
        );
}

#[test]
fn a_failed_connection_is_reported_once_nothing_else_explains_it() {
    assert_eq!(
        health_failure_for_state(
            facts(false, false),
            ConnectionState::Failed,
            AuthenticationState::None,
            "docs"
        ),
        Some("Connection or discovery failed; check the trusted profile configuration and trace logs.".to_owned()),
    );
}

#[test]
fn a_working_server_has_nothing_to_report() {
    assert_eq!(
        health_failure_for_state(
            facts(true, false),
            ConnectionState::Ready,
            AuthenticationState::Authenticated,
            "docs"
        ),
        None,
    );
}

#[test]
fn a_server_asking_for_credentials_needs_them_whatever_its_connection_did() {
    for connection in [
        ConnectionState::Ready,
        ConnectionState::Disconnected,
        ConnectionState::Connecting,
    ] {
        let failure = health_failure_for_state(facts(false, false), connection, AuthenticationState::Required, "docs")
            .expect("a server asking for credentials");
        assert!(failure.contains("/mcp auth docs --open"));
    }
}

#[test]
fn the_authentication_command_cannot_carry_terminal_controls() {
    let failure = health_failure_for_state(
        facts(false, false),
        ConnectionState::Failed,
        AuthenticationState::Required,
        "docs\u{1b}[2J",
    )
    .expect("a server asking for credentials");
    assert!(!failure.contains('\u{1b}'));
    assert!(!failure.contains("<name>"));
}

#[test]
fn a_server_answered_with_a_workload_grant_is_not_signed_in_to() {
    let failure = health_failure_for_state(
        facts(false, true),
        ConnectionState::Failed,
        AuthenticationState::Required,
        "idp",
    )
    .expect("a refused grant is something to report");
    assert!(failure.contains("workload authorization grant"), "{failure}");
    assert!(!failure.contains("/mcp auth"), "signing in is not offered: {failure}");
}

fn facts(required: bool, workload_grant: bool) -> ServerConfigFacts {
    ServerConfigFacts {
        required,
        workload_grant,
        ..ServerConfigFacts::default()
    }
}
