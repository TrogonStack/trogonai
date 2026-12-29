use super::*;
use crate::bindings::trogonstack::trogonai_mcp::types;

fn server(
    id: &str,
    state: client::ServerState,
    authentication: client::AuthenticationState,
    tools: bool,
) -> client::ConfiguredServer {
    client::ConfiguredServer {
        id: client::ServerId { value: id.to_owned() },
        state,
        authentication,
        info: None,
        capabilities: types::Capabilities {
            tools,
            resources: false,
            resource_templates: false,
            prompts: false,
            completion: false,
            elicitation_form: false,
            elicitation_url: false,
            tools_list_changed: false,
            resources_list_changed: false,
            prompts_list_changed: false,
            resources_subscribe: false,
        },
    }
}

fn catalog() -> HostCatalog {
    let mut docs = server(
        "docs",
        client::ServerState::Ready,
        client::AuthenticationState::Ready,
        true,
    );
    docs.info = Some(types::ServerInfo {
        name: "Docs".to_owned(),
        version: "1.2".to_owned(),
        instructions: None,
    });
    HostCatalog::from_entries(&[
        ServerEntry {
            server: docs,
            tools: ToolListing::Names(vec!["search".to_owned(), "read\x1b[31m".to_owned()]),
        },
        ServerEntry {
            server: server(
                "vault",
                client::ServerState::Ready,
                client::AuthenticationState::SignedOut,
                false,
            ),
            tools: ToolListing::NotOffered,
        },
    ])
}

#[test]
fn the_listing_says_only_what_the_broker_said_and_escapes_names() {
    let listing = catalog().list_servers_and_tools().expect("the catalog lists");

    assert_eq!(
        listing,
        "MCP servers (2 servers):\n\
             \x20 docs state=ready auth=ready\n\
             \x20   name=Docs version=1.2\n\
             \x20   tools=2: search read\\x1b[31m\n\
             \x20 vault state=ready auth=signed-out\n\
             \x20   tools=unavailable\n"
    );
}

#[test]
fn the_summary_counts_a_signed_out_server_as_needing_auth_not_as_ready() {
    assert_eq!(
        catalog().summarize_servers().expect("the catalog summarizes"),
        Some("MCP: 2 servers \u{2014} 1 ready, 0 connecting, 1 needs auth, 0 failed.".to_owned())
    );
    assert_eq!(
        HostCatalog::from_entries(&[])
            .summarize_servers()
            .expect("an empty catalog summarizes"),
        Some("MCP: no servers configured.".to_owned())
    );
    assert_eq!(
        HostCatalog::from_entries(&[])
            .list_servers_and_tools()
            .expect("an empty catalog lists"),
        "No MCP servers configured.\n"
    );
}

#[test]
fn bare_mcp_summarizes_list_lists_and_host_only_subcommands_are_unsupported() {
    let catalog = catalog();
    let request = Request::new(&catalog);

    let bare = answer("", &request).expect("bare /mcp answers");
    assert_eq!(bare.display, Display::Block(catalog.summary.clone()));
    assert!(!bare.reload);

    let list = answer(" list ", &request).expect("/mcp list answers");
    assert_eq!(list.display, Display::Block(catalog.listing.clone()));

    for rest in [
        " add docs node server.js",
        " remove docs",
        " auth docs",
        " logout docs",
        " path",
        " reload",
    ] {
        assert_eq!(
            answer(rest, &request),
            Err(ProviderError::Unsupported),
            "{rest:?} is the host's to carry out"
        );
    }
    assert_eq!(
        answer(" frobnicate", &request)
            .expect("an unknown subcommand answers")
            .display,
        Display::Line("usage: /mcp [list|resource|prompt]".to_owned())
    );
}

#[test]
fn only_mcp_and_mcp_with_arguments_are_the_mcp_command() {
    assert_eq!(command_rest("/mcp"), Some(""));
    assert_eq!(command_rest("/mcp list"), Some(" list"));
    assert_eq!(command_rest("/mcpx"), None);
    assert_eq!(command_rest("/model"), None);
    assert_eq!(command_rest("mcp"), None);
}

#[test]
fn a_server_that_will_not_list_its_tools_does_not_hide_the_others() {
    let mut docs = server(
        "docs",
        client::ServerState::Ready,
        client::AuthenticationState::Ready,
        true,
    );
    docs.capabilities.resources = true;
    docs.capabilities.prompts = true;
    let listing = HostCatalog::from_entries(&[
        ServerEntry {
            server: server(
                "vault",
                client::ServerState::Failed,
                client::AuthenticationState::Ready,
                true,
            ),
            tools: ToolListing::Failed(broker_error(client::BrokerError::Denied)),
        },
        ServerEntry {
            server: docs,
            tools: ToolListing::Names(vec!["search".to_owned()]),
        },
    ])
    .listing;

    assert_eq!(
        listing,
        "MCP servers (2 servers):\n\
             \x20 vault state=failed auth=ready\n\
             \x20   tools=failed: the host denied MCP access\n\
             \x20 docs state=ready auth=ready\n\
             \x20   tools=1: search\n\
             \x20   features=resources,prompts\n"
    );
}

/// Answers with what it was asked, except for the prompts it does not have.
struct Echo;

impl trogonai_harness_mcp::command_provider::ServerFeatures for Echo {
    fn list_resources(&self, server_name: &str, include_templates: bool) -> Result<String, ProviderError> {
        Ok(format!("{server_name} templates={include_templates}"))
    }

    fn read_resource(&self, _server_name: &str, _uri: &str) -> Result<String, ProviderError> {
        Err(broker_error(client::BrokerError::Denied))
    }

    fn get_prompt(&self, server_name: &str, prompt_name: &str, arguments_json: &str) -> Result<String, ProviderError> {
        Ok(format!("{server_name} {prompt_name} {arguments_json}"))
    }
}

#[test]
fn resource_and_prompt_commands_reach_the_features_and_say_when_they_cannot() {
    let catalog = catalog();
    let request = Request {
        features: Some(&Echo),
        ..Request::new(&catalog)
    };
    for (rest, expected) in [
        (" resource list docs", Display::Block("docs templates=false".to_owned())),
        (
            "resource\ttemplates docs",
            Display::Block("docs templates=true".to_owned()),
        ),
        (
            " resource read docs file:///secret",
            Display::Line("MCP resource read failed: the host denied MCP access.".to_owned()),
        ),
        (
            " prompt get docs review {\"depth\":2}",
            Display::Block("docs review {\"depth\":2}".to_owned()),
        ),
        (
            " prompt list docs",
            Display::Line("MCP prompts are unavailable here.".to_owned()),
        ),
        (
            " resource",
            Display::Line("usage: /mcp resource [list|templates|read|complete] ...".to_owned()),
        ),
        (
            " prompt",
            Display::Line("usage: /mcp prompt [list|get|complete] ...".to_owned()),
        ),
    ] {
        let outcome = answer(rest, &request).expect("the command answers");
        assert_eq!(outcome.display, expected, "{rest:?}");
        assert!(!outcome.reload, "{rest:?} changes nothing");
    }
}
