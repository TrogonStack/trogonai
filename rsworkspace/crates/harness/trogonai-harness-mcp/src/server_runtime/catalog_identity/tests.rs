use super::*;
use crate::feature_cache::{CacheKeyInput, Capability, Freshness, build_cache_key};
use crate::server_runtime::catalog::McpServerConfig;

fn metadata(scope: CacheScope) -> SnapshotMetadata {
    SnapshotMetadata {
        key: build_cache_key(CacheKeyInput {
            server_identity: "docs",
            protocol_version: "2024-11-05",
            capability: Capability::ToolsList,
            normalized_arguments: "{}",
            scope,
            auth_identity: [3_u8; 32],
        }),
        connection_generation: 1,
        catalog_generation: 1,
        fetched_at_ms: 0,
        expires_at_ms: 0,
        scope,
        freshness: Freshness::default(),
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0_u8; 32],
        subscription: None,
    }
}

fn tool() -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: "search".to_owned(),
        prefixed_name: "mcp_docs_search".to_owned(),
        title: None,
        description: String::new(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: String::new(),
        server_instructions: None,
    }
}

fn snapshot(server: &McpServer) -> ToolCallSnapshot {
    let tool = tool();
    ToolCallSnapshot {
        server_name: tool.server_name.clone(),
        original_name: tool.original_name.clone(),
        prefixed_name: tool.prefixed_name.clone(),
        input_schema_json: tool.input_schema_json.clone(),
        output_schema_json: tool.output_schema_json.clone(),
        cache_key: server.connection.tool_catalog.metadata.expect("a stamped catalog").key,
        connection_generation: 0,
        catalog_generation: 0,
        stdio_generation: None,
    }
}

fn server(scope: CacheScope) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    server.connection.tool_catalog.tools = vec![tool()];
    server.connection.tool_catalog.metadata = Some(metadata(scope));
    server.connection.tool_catalog.available = true;
    server.connection_generation = 4;
    server.catalog_generation = 9;
    server
}

#[test]
fn a_catalog_nobody_had_to_authenticate_for_belongs_to_everybody() {
    let mut server = server(CacheScope::Public);
    server.auth_generation = 12;
    assert!(server_catalog_available(&server));
    assert_eq!(catalog_auth_witness(&server), None);
}

#[test]
fn a_private_catalog_stops_being_available_when_somebody_else_authenticates() {
    let mut server = server(CacheScope::Private);
    assert!(server_catalog_available(&server));
    let witness = catalog_auth_witness(&server).expect("a private catalog is witnessed");
    server.auth_generation = 1;
    assert!(!server_catalog_available(&server));
    assert_eq!(
        validate_catalog_auth_witness(&server, Some(witness)),
        Err(CatalogChangedError)
    );
}

#[test]
fn a_catalog_a_server_is_not_offering_is_not_available() {
    let mut server = server(CacheScope::Public);
    server.connection.tool_catalog.available = false;
    assert!(!server_catalog_available(&server));
}

#[test]
fn nothing_to_witness_is_nothing_to_check() {
    let server = server(CacheScope::Public);
    assert_eq!(validate_catalog_auth_witness(&server, None), Ok(()));
    assert_eq!(validate_catalog_auth_witnesses(&[]), Ok(()));
}

#[test]
fn every_witness_a_call_was_planned_under_has_to_still_hold() {
    let first = server(CacheScope::Private);
    let mut second = server(CacheScope::Private);
    second.auth_generation = 5;
    let witnesses = [
        CatalogAuthWitness {
            server: &first,
            generation: first.auth_generation,
        },
        CatalogAuthWitness {
            server: &second,
            generation: 4,
        },
    ];
    assert_eq!(validate_catalog_auth_witnesses(&witnesses), Err(CatalogChangedError));
}

#[test]
fn a_tool_that_was_reshaped_is_not_the_tool_that_was_snapshotted() {
    let server = server(CacheScope::Public);
    let mut taken = snapshot(&server);
    assert!(server_has_snapshot_tool(&server, &taken));
    taken.input_schema_json = r#"{"type":"object"}"#.to_owned();
    assert!(!server_has_snapshot_tool(&server, &taken));
}

#[test]
fn a_snapshot_of_a_tool_still_offered_is_moved_onto_the_current_catalog() {
    let server = server(CacheScope::Public);
    let mut taken = snapshot(&server);
    assert!(refresh_snapshot_generations_if_identity_matches(
        &server,
        &mut taken,
        Some(3)
    ));
    assert_eq!(taken.connection_generation, 4);
    assert_eq!(taken.catalog_generation, 9);
    assert_eq!(taken.stdio_generation, Some(3));
}

#[test]
fn a_snapshot_of_a_catalog_that_went_is_left_where_it_was() {
    let mut server = server(CacheScope::Public);
    let mut taken = snapshot(&server);
    server.connection.tool_catalog.tools.clear();
    assert!(!refresh_snapshot_generations_if_identity_matches(
        &server, &mut taken, None
    ));
    assert_eq!(taken.connection_generation, 0);
    assert_eq!(taken.stdio_generation, None);
}
fn current_snapshot(server: &McpServer) -> ToolCallSnapshot {
    let mut taken = snapshot(server);
    taken.connection_generation = server.connection_generation;
    taken.catalog_generation = server.catalog_generation;
    taken
}

#[test]
fn a_remote_call_is_still_current_when_the_catalog_it_was_planned_on_is() {
    let mut server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    assert!(snapshot_still_current(
        &server,
        &taken,
        false,
        SnapshotConnection::Remote
    ));
    server.catalog_generation += 1;
    assert!(!snapshot_still_current(
        &server,
        &taken,
        false,
        SnapshotConnection::Remote
    ));
}

#[test]
fn a_call_planned_over_pipes_that_have_since_been_reopened_is_not_current() {
    let server = server(CacheScope::Public);
    let mut taken = current_snapshot(&server);
    taken.stdio_generation = Some(2);
    assert!(snapshot_still_current(
        &server,
        &taken,
        false,
        SnapshotConnection::Stdio {
            current: Some(2),
            planned: 2,
        }
    ));
    assert!(!snapshot_still_current(
        &server,
        &taken,
        false,
        SnapshotConnection::Stdio {
            current: Some(3),
            planned: 2,
        }
    ));
}

#[test]
fn a_call_planned_over_pipes_that_are_gone_is_not_current() {
    let server = server(CacheScope::Public);
    let mut taken = current_snapshot(&server);
    taken.stdio_generation = Some(2);
    assert!(!snapshot_still_current(
        &server,
        &taken,
        false,
        SnapshotConnection::Stdio {
            current: None,
            planned: 2,
        }
    ));
}

#[test]
fn a_call_that_never_named_a_run_of_the_pipes_is_not_about_this_one() {
    let server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    assert_eq!(taken.stdio_generation, None);
    assert!(!snapshot_still_current(
        &server,
        &taken,
        false,
        SnapshotConnection::Stdio {
            current: Some(2),
            planned: 2,
        }
    ));
}

#[test]
fn a_server_still_holding_the_catalog_a_call_was_planned_against_serves_it() {
    let server = server(CacheScope::Public);
    assert!(server_serves_snapshot(&server, &current_snapshot(&server), false));
}

#[test]
fn a_refetched_catalog_is_not_the_catalog_a_call_was_planned_against() {
    let mut server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    server.catalog_generation += 1;
    assert!(!server_serves_snapshot(&server, &taken, false));
}

#[test]
fn a_reconnected_server_is_not_the_server_a_call_was_planned_against() {
    let mut server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    server.connection_generation += 1;
    assert!(!server_serves_snapshot(&server, &taken, false));
}

#[test]
fn a_subscription_that_saw_a_change_stops_the_call_it_was_planned_for() {
    let server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    assert!(server_serves_snapshot(&server, &taken, false));
    assert!(!server_serves_snapshot(&server, &taken, true));
}

#[test]
fn a_catalog_that_was_never_stamped_serves_nothing() {
    let mut server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    server.connection.tool_catalog.metadata = None;
    assert!(!server_serves_snapshot(&server, &taken, false));
}

#[test]
fn a_tool_the_server_stopped_offering_is_not_served() {
    let mut server = server(CacheScope::Public);
    let taken = current_snapshot(&server);
    server.connection.tool_catalog.tools.clear();
    assert!(!server_serves_snapshot(&server, &taken, false));
}

#[test]
fn a_planned_call_writes_down_every_generation_it_depends_on() {
    let server = server(CacheScope::Public);
    let snapshot = ToolCallSnapshot::of(&server, &tool()).expect("the catalog is stamped");
    assert_eq!(snapshot.server_name, "docs");
    assert_eq!(snapshot.prefixed_name, "mcp_docs_search");
    assert_eq!(snapshot.connection_generation, 4);
    assert_eq!(snapshot.catalog_generation, 9);
    assert_eq!(
        snapshot.cache_key,
        server.connection.tool_catalog.metadata.expect("a stamped catalog").key,
    );
}

#[test]
fn a_transport_without_sessions_writes_down_no_session() {
    let server = server(CacheScope::Public);
    let snapshot = ToolCallSnapshot::of(&server, &tool()).expect("the catalog is stamped");
    assert_eq!(snapshot.stdio_generation, None);
}

#[test]
fn a_call_cannot_be_planned_against_a_catalog_that_was_never_stamped() {
    let mut server = server(CacheScope::Public);
    server.connection.tool_catalog.metadata = None;
    assert_eq!(
        ToolCallSnapshot::of(&server, &tool()).err(),
        Some(ToolCatalogUnavailableError),
    );
}

#[test]
fn a_ready_server_witnesses_every_generation_an_answer_has_to_match() {
    let servers = vec![server(CacheScope::Public)];
    let mut ready = servers;
    ready[0].state = ServerState::Ready;
    ready[0].auth_generation = 7;

    let witness = input_identity_witness(
        &ready,
        "docs",
        RuntimeIdentity {
            generation: 3,
            discovering: false,
            retiring: false,
        },
    )
    .expect("a ready server can be asked");

    assert_eq!(
        witness,
        InputIdentityWitness {
            runtime_generation: 3,
            connection_generation: 4,
            client_generation: 4,
            catalog_generation: 9,
            auth_generation: 7,
        }
    );
}

#[test]
fn a_server_that_is_not_ready_is_not_one_questions_are_put_to() {
    let servers = vec![server(CacheScope::Public)];

    assert_eq!(
        input_identity_witness(
            &servers,
            "docs",
            RuntimeIdentity {
                generation: 3,
                discovering: false,
                retiring: false,
            },
        ),
        None
    );
}

#[test]
fn nothing_is_witnessed_while_the_catalogs_are_still_being_filled_in() {
    let mut servers = vec![server(CacheScope::Public)];
    servers[0].state = ServerState::Ready;

    assert_eq!(
        input_identity_witness(
            &servers,
            "docs",
            RuntimeIdentity {
                generation: 3,
                discovering: true,
                retiring: false,
            },
        ),
        None
    );
}

#[test]
fn a_runtime_being_given_up_witnesses_nothing_it_could_not_apply() {
    let mut servers = vec![server(CacheScope::Public)];
    servers[0].state = ServerState::Ready;

    assert_eq!(
        input_identity_witness(
            &servers,
            "docs",
            RuntimeIdentity {
                generation: 3,
                discovering: false,
                retiring: true,
            },
        ),
        None
    );
}

#[test]
fn a_server_nobody_configured_has_no_generations_to_witness() {
    let mut servers = vec![server(CacheScope::Public)];
    servers[0].state = ServerState::Ready;

    assert_eq!(
        input_identity_witness(
            &servers,
            "notes",
            RuntimeIdentity {
                generation: 3,
                discovering: false,
                retiring: false,
            },
        ),
        None
    );
}

fn attached(server: &mut McpServer, generation: u64) {
    let child = trogonai_harness_host::memory::ScriptedChild::new();
    let dispatcher = futures_executor::block_on(crate::stdio_dispatcher::Dispatcher::start(
        &child,
        trogonai_harness_host::Command::new("server"),
        generation,
        64 * 1024,
    ))
    .expect("the scripted child starts");
    server.connection.transport = crate::server_runtime::server::ServerTransport::Stdio(Box::new(dispatcher));
}

#[test]
fn a_call_that_never_left_is_moved_onto_the_connection_recovery_put_in_place() {
    let mut server = server(CacheScope::Public);
    attached(&mut server, 3);
    let mut taken = snapshot(&server);

    assert!(refresh_snapshot_after_unsent_recovery(&server, &mut taken, 3));
    assert_eq!(taken.connection_generation, 4);
    assert_eq!(taken.catalog_generation, 9);
    assert_eq!(taken.stdio_generation, Some(3));
}

#[test]
fn a_call_that_never_left_is_not_moved_onto_some_other_connection() {
    let mut server = server(CacheScope::Public);
    attached(&mut server, 5);
    let mut taken = snapshot(&server);

    assert!(!refresh_snapshot_after_unsent_recovery(&server, &mut taken, 3));
    assert_eq!(taken.stdio_generation, None);
}

#[test]
fn a_server_holding_no_connection_carries_nothing_forward() {
    let server = server(CacheScope::Public);
    let mut taken = snapshot(&server);

    assert!(!refresh_snapshot_after_unsent_recovery(&server, &mut taken, 3));
}

#[test]
fn a_call_naming_a_tool_the_replacement_no_longer_offers_is_left_where_it_was() {
    let mut server = server(CacheScope::Public);
    attached(&mut server, 3);
    let mut taken = snapshot(&server);
    server.connection.tool_catalog.tools.clear();

    assert!(!refresh_snapshot_after_unsent_recovery(&server, &mut taken, 3));
    assert_eq!(taken.connection_generation, 0);
}
