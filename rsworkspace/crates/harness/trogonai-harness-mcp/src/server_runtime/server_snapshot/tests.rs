use super::*;
use crate::feature_cache::{CacheKey, CacheScope, Capability, Freshness, SnapshotMetadata};
use crate::health::CacheFreshness;
use crate::model_catalog::Availability;

fn metadata(retry_at_ms: u64, refresh_attempt: u8) -> SnapshotMetadata {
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
        expires_at_ms: 10_000,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt,
        retry_at_ms,
        content_digest: [0; 32],
        subscription: None,
    }
}

fn ready_facts<'server>(name: &'server str) -> ServerHealthFacts<'server> {
    ServerHealthFacts {
        identity: ServerIdentityFacts {
            configured_name: name,
            negotiated_name: Some("Docs Server"),
            negotiated_version: Some("1.2.3"),
            negotiated_protocol_version: "2026-07-28",
        },
        config: ServerConfigFacts {
            required: true,
            ..ServerConfigFacts::default()
        },
        connection: ServerConnectionFacts {
            published: ConnectionState::Ready,
            transport_running: Some(true),
            credentials_present: true,
            challenge_present: false,
        },
        catalogs: ServerCatalogFacts {
            tools: CatalogCount {
                advertised: true,
                available: true,
                count: 3,
            },
            resources: CatalogCount {
                advertised: true,
                available: false,
                count: 0,
            },
            metadata: CatalogMetadata {
                tools: Some(metadata(0, 0)),
                ..CatalogMetadata::default()
            },
            generation: 4,
            ..ServerCatalogFacts::default()
        },
    }
}

#[test]
fn configured_credentials_are_not_working_credentials() {
    let none = ServerConfigFacts::default();
    assert_eq!(none.configured_authentication_state(), AuthenticationState::None);
    let configured = ServerConfigFacts {
        authentication_configured: true,
        ..ServerConfigFacts::default()
    };
    assert_eq!(
        configured.configured_authentication_state(),
        AuthenticationState::Configured
    );
}

#[test]
fn what_the_server_said_outranks_what_the_profile_holds() {
    let config = ServerConfigFacts {
        authentication_configured: true,
        ..ServerConfigFacts::default()
    };
    let accepted = ServerConnectionFacts {
        credentials_present: true,
        challenge_present: true,
        ..ServerConnectionFacts::default()
    };
    assert_eq!(
        accepted.authentication_state(config),
        AuthenticationState::Authenticated
    );

    let challenged = ServerConnectionFacts {
        challenge_present: true,
        ..ServerConnectionFacts::default()
    };
    assert_eq!(challenged.authentication_state(config), AuthenticationState::Required);

    let quiet = ServerConnectionFacts::default();
    assert_eq!(quiet.authentication_state(config), AuthenticationState::Configured);
}

#[test]
fn a_ready_server_whose_transport_died_is_reported_failed() {
    let facts = ServerConnectionFacts {
        published: ConnectionState::Ready,
        transport_running: Some(false),
        ..ServerConnectionFacts::default()
    };
    assert_eq!(facts.observed(), ConnectionState::Failed);
}

#[test]
fn a_capability_that_was_never_advertised_has_none_of_it() {
    let absent = CatalogCount::default();
    assert_eq!(absent.reported(), Some(0));

    let unfetched = CatalogCount {
        advertised: true,
        available: false,
        count: 0,
    };
    assert_eq!(unfetched.reported(), None);
}

#[test]
fn a_server_with_no_subscription_reports_none() {
    let facts = ServerCatalogFacts::default();
    assert_eq!(facts.subscription_state(), SubscriptionState::Unavailable);
}

#[test]
fn a_subscription_awaiting_acknowledgement_is_still_starting() {
    let facts = ServerCatalogFacts {
        subscription: SubscriptionObservation {
            present: true,
            requires_acknowledgement: true,
            ..SubscriptionObservation::default()
        },
        ..ServerCatalogFacts::default()
    };
    assert_eq!(facts.subscription_state(), SubscriptionState::Starting);
}

#[test]
fn a_ready_server_reports_what_it_negotiated() {
    let facts = ready_facts("docs");
    let snapshot = facts.snapshot(9, 1_000);
    assert_eq!(snapshot.configured_name, "docs");
    assert_eq!(snapshot.negotiated_name.as_deref(), Some("Docs Server"));
    assert_eq!(snapshot.negotiated_version.as_deref(), Some("1.2.3"));
    assert_eq!(snapshot.protocol_version.as_deref(), Some("2026-07-28"));
    assert_eq!(snapshot.connection, ConnectionState::Ready);
    assert_eq!(snapshot.authentication, AuthenticationState::Authenticated);
    assert_eq!(snapshot.counts.tools, Some(3));
    assert_eq!(snapshot.counts.resources, None);
    assert_eq!(snapshot.counts.prompts, Some(0));
    assert_eq!(snapshot.cache_freshness, CacheFreshness::Fresh);
    assert_eq!(snapshot.runtime_generation, 9);
    assert_eq!(snapshot.catalog_generation, 4);
    assert_eq!(snapshot.failure, None);
}

#[test]
fn a_protocol_that_was_never_negotiated_is_left_out() {
    let mut facts = ready_facts("docs");
    facts.identity.negotiated_protocol_version = "";
    facts.identity.negotiated_name = None;
    facts.identity.negotiated_version = None;
    let snapshot = facts.snapshot(1, 0);
    assert_eq!(snapshot.protocol_version, None);
    assert_eq!(snapshot.negotiated_name, None);
    assert_eq!(snapshot.negotiated_version, None);
}

#[test]
fn a_name_a_server_chose_cannot_carry_control_sequences() {
    let mut facts = ready_facts("docs");
    facts.identity.negotiated_name = Some("evil\u{1b}[2Jname");
    let snapshot = facts.snapshot(1, 0);
    assert!(!snapshot.negotiated_name.expect("a name was set").contains('\u{1b}'));
}

#[test]
fn the_soonest_retry_of_the_four_is_the_one_shown() {
    let mut facts = ready_facts("docs");
    facts.catalogs.metadata = CatalogMetadata {
        tools: Some(metadata(5_000, 2)),
        prompts: Some(metadata(3_000, 4)),
        ..CatalogMetadata::default()
    };
    facts.catalogs.restart_attempts = 1;
    let snapshot = facts.snapshot(1, 1_000);
    assert_eq!(snapshot.retry_in_ms, Some(2_000));
    assert_eq!(snapshot.retry_attempt, 4);
}

#[test]
fn a_failed_required_server_says_what_to_do_about_it() {
    let mut facts = ready_facts("docs");
    facts.connection.published = ConnectionState::Failed;
    facts.connection.credentials_present = false;
    let snapshot = facts.snapshot(1, 0);
    assert_eq!(
        snapshot.failure.as_deref(),
        Some("Connection or discovery failed; check the trusted profile configuration and trace logs.")
    );
}

#[test]
fn a_server_still_being_discovered_reads_as_connecting() {
    let snapshot = snapshot_before_discovery_publication("docs", ServerConfigFacts::default(), 3, true);
    assert_eq!(snapshot.connection, ConnectionState::Connecting);
    assert_eq!(snapshot.runtime_generation, 3);
    assert_eq!(snapshot.counts, CapabilityCounts::default());
    assert_eq!(snapshot.subscription, SubscriptionState::Unavailable);
}

#[test]
fn a_required_server_switched_off_says_so_before_discovery() {
    let snapshot = snapshot_before_discovery_publication(
        "docs",
        ServerConfigFacts {
            enabled: false,
            required: true,
            ..ServerConfigFacts::default()
        },
        1,
        true,
    );
    assert_eq!(snapshot.connection, ConnectionState::Disabled);
    assert_eq!(
        snapshot.failure.as_deref(),
        Some("Enable this required server or mark it optional.")
    );
}

#[test]
fn the_model_is_told_only_about_tools_it_could_call() {
    let facts = ready_facts("docs");
    let names = vec![
        "docs__read".to_owned(),
        "docs__write".to_owned(),
        "docs__list".to_owned(),
    ];
    let summary = server_model_summary("docs", &facts, false, &names, |name| name != "docs__write");
    assert_eq!(summary.name, "docs");
    assert_eq!(summary.availability, Availability::Ready);
    assert_eq!(summary.tool_count, Some(2));
}

#[test]
fn a_server_that_has_not_been_reached_has_no_tool_count() {
    let mut facts = ready_facts("docs");
    facts.connection.published = ConnectionState::Disconnected;
    let summary = server_model_summary("docs", &facts, false, &[], |_| true);
    assert_eq!(summary.tool_count, None);
}

#[test]
fn an_optional_server_left_for_later_says_so_rather_than_looking_broken() {
    let mut facts = ready_facts("docs");
    facts.config.required = false;
    facts.connection.published = ConnectionState::Disconnected;
    facts.connection.credentials_present = false;
    let summary = server_model_summary("docs", &facts, true, &[], |_| true);
    assert_eq!(summary.availability, Availability::AvailableOnDemand);
}
