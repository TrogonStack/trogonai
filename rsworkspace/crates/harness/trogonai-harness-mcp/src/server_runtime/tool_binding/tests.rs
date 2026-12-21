use trogonai_harness_types::ContentHash;

use super::*;
use crate::contract::McpTransport;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::server::McpServer;

fn tool() -> McpTool {
    McpTool {
        server_name: "fixture".to_owned(),
        original_name: "echo".to_owned(),
        prefixed_name: "mcp_fixture_echo".to_owned(),
        description: "Echo".to_owned(),
        input_schema_json: "{\"type\":\"object\"}".to_owned(),
        output_schema_json: None,
        title: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        server_instructions: None,
        search_text: "echo".to_owned(),
    }
}

fn server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "fixture".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.connection_generation = 7;
    server.catalog_generation = 11;
    server.auth_generation = 2;
    server.state = ServerState::Ready;
    server.stdio_protocol = StdioProtocol::Modern;
    server
}

#[test]
fn a_binding_names_both_generations_and_the_definition_digest() {
    let server = server();
    let binding = binding_for_snapshot(3, &server, &tool());

    assert_eq!(binding.runtime_generation, 3);
    assert_eq!(binding.connection_generation, 7);
    assert_eq!(binding.catalog_generation, 11);
    assert_eq!(binding.auth_generation, 2);
    assert_eq!(binding.authority_id, server.authority.id());
    assert_ne!(binding.definition_digest, ContentHash::from_bytes([0_u8; 32]));
}

#[test]
fn newly_configured_servers_do_not_reuse_the_previous_tool_authority() {
    let previous = server();
    let replacement = server();
    let old_binding = binding_for_snapshot(3, &previous, &tool());
    let new_binding = binding_for_snapshot(3, &replacement, &tool());
    assert!(!old_binding.same_definition(new_binding));
}

#[test]
fn a_reworded_instruction_is_a_different_binding() {
    let mut server = server();
    let first = binding_for_snapshot(3, &server, &tool());
    server.connection.instructions = Some("Use echo for smoke tests.".to_owned());
    let second = binding_for_snapshot(3, &server, &tool());

    assert!(!first.same_definition(second));
}
