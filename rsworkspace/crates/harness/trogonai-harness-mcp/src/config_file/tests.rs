use super::*;

fn load(json: &str) -> Result<Vec<ServerConfig>, ConfigError> {
    load_config_from_json(json)
}

fn only(json: &str) -> ServerConfig {
    let mut configs = load(json).expect("the document configures one server");
    assert_eq!(configs.len(), 1, "the document configures one server");
    configs.remove(0)
}

#[test]
fn a_profile_that_has_never_configured_a_server_reads_as_none() {
    assert_eq!(load("{}"), Ok(Vec::new()));
    assert_eq!(load(r#"{"mcp":{}}"#), Ok(Vec::new()));
    assert_eq!(load("["), Err(ConfigError::InvalidJson));
    assert_eq!(load("[]"), Err(ConfigError::RootMustBeObject));
    assert_eq!(load(r#"{"mcp":[]}"#), Err(ConfigError::ServersMustBeObject));
}

#[test]
fn a_stdio_server_is_read_with_the_defaults_nobody_had_to_write() {
    let config = only(r#"{"mcp":{"tools":{"command":"node","args":["server.js"]}}}"#);

    assert_eq!(config.name, "tools");
    assert_eq!(config.transport, McpTransport::Stdio);
    assert_eq!(config.command.as_deref(), Some("node"));
    assert_eq!(config.args, vec![String::from("server.js")]);
    assert!(config.enabled);
    assert!(!config.required);
    assert_eq!(config.startup_timeout_ms, DEFAULT_STARTUP_TIMEOUT_MS);
    assert_eq!(config.operation_timeout_ms, DEFAULT_OPERATION_TIMEOUT_MS);
    assert_eq!(config.restart_limit, DEFAULT_RESTART_LIMIT);
    assert!(!config.allow_stored_credentials);
}

#[test]
fn a_command_written_as_one_array_is_the_program_and_then_its_arguments() {
    let config = only(r#"{"mcp":{"tools":{"command":["node","server.js","--port","0"]}}}"#);

    assert_eq!(config.command.as_deref(), Some("node"));
    assert_eq!(
        config.args,
        vec![String::from("server.js"), String::from("--port"), String::from("0"),],
    );
}

#[test]
fn a_stdio_entry_that_names_no_program_is_refused() {
    assert_eq!(load(r#"{"mcp":{"tools":{}}}"#), Err(ConfigError::InvalidCommand),);
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":[]}}}"#),
        Err(ConfigError::InvalidCommand),
    );
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":["node",7]}}}"#),
        Err(ConfigError::InvalidCommand),
    );
}

#[test]
fn a_remote_server_may_present_the_credentials_already_on_this_machine() {
    let config = only(r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/api"}}}"#);

    assert_eq!(config.transport, McpTransport::Http);
    assert_eq!(config.url.as_deref(), Some("https://mcp.example/api"));
    assert!(config.allow_stored_credentials);
}

#[test]
fn an_endpoint_that_would_carry_a_token_in_the_clear_is_refused_while_it_is_still_text() {
    assert_eq!(
        load(r#"{"mcp":{"docs":{"type":"http","url":"http://mcp.example/api"}}}"#),
        Err(ConfigError::InvalidUrl),
    );
    assert_eq!(load(r#"{"mcp":{"docs":{"type":"sse"}}}"#), Err(ConfigError::MissingUrl),);
}

#[test]
fn a_streamable_http_entry_reads_as_http_in_both_profile_shapes() {
    for document in [
        r#"{"mcp":{"web":{"type":"streamable-http","url":"https://w.example/mcp"}}}"#,
        r#"{"mcpServers":{"web":{"type":"streamable-http","url":"https://w.example/mcp"}}}"#,
    ] {
        let result = parse_profile_document(document).expect("the document parses");
        assert_eq!(result.configs.len(), 1, "{document}");
        assert_eq!(result.configs[0].transport, McpTransport::Http, "{document}");
    }
}

#[test]
fn a_streamable_http_entry_under_an_unsupported_key_reads_as_a_server() {
    let result =
        parse_profile_document(r#"{"MCP-Servers":{"web":{"type":"streamable-http"}}}"#).expect("the document parses");

    assert_eq!(
        result.diagnostic.as_ref().and_then(ProfileConfigWarning::key),
        Some("MCP-Servers")
    );
}

#[test]
fn a_transport_trogonai_does_not_speak_is_refused_rather_than_treated_as_a_local_one() {
    assert_eq!(
        load(r#"{"mcp":{"docs":{"type":"grpc","command":"node"}}}"#),
        Err(ConfigError::InvalidType),
    );
    assert_eq!(
        load(r#"{"mcp":{"docs":{"type":7,"command":"node"}}}"#),
        Err(ConfigError::InvalidType),
    );
    assert_eq!(
        only(r#"{"mcp":{"docs":{"type":"stdio","command":"node"}}}"#).transport,
        McpTransport::Stdio,
    );
}

#[test]
fn an_authorization_header_written_into_the_file_is_never_read_from_it() {
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "headers":{"Authorization":"Bearer secret"}}}}"#
        ),
        Err(ConfigError::InvalidHeaders),
    );
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "header_env":{"authorization":"TOKEN"}}}}"#
        ),
        Err(ConfigError::InvalidHeaders),
    );
}

#[test]
fn a_header_the_transport_sets_itself_is_refused_from_a_configuration_file() {
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "headers":{"content-length":"7"}}}}"#
        ),
        Err(ConfigError::InvalidHeaders),
    );
}

#[test]
fn a_header_read_from_the_environment_has_to_name_a_variable() {
    let config = only(
        r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
               "header_env":{"x-token":"MCP_TOKEN"}}}}"#,
    );
    assert_eq!(
        config.header_env,
        vec![HttpHeaderEnv {
            name: String::from("x-token"),
            env: String::from("MCP_TOKEN"),
        }],
    );

    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "header_env":{"x-token":"not a variable"}}}}"#
        ),
        Err(ConfigError::InvalidHeaders),
    );
}

#[test]
fn a_bearer_token_is_taken_from_the_environment_and_never_from_the_file() {
    let config = only(
        r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
               "bearer_token_env":"MCP_TOKEN"}}}"#,
    );
    assert_eq!(config.bearer_token_env.as_deref(), Some("MCP_TOKEN"));

    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "bearer_token_env":"9lives"}}}"#
        ),
        Err(ConfigError::InvalidBearerEnvironment),
    );
}

#[test]
fn a_timeout_has_to_be_a_duration_something_could_finish_within() {
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":"node","startup_timeout_ms":0}}}"#),
        Err(ConfigError::InvalidStartupTimeout),
    );
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":"node","operation_timeout_ms":-1}}}"#),
        Err(ConfigError::InvalidOperationTimeout),
    );
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":"node","operation_timeout_ms":1.5}}}"#),
        Err(ConfigError::InvalidOperationTimeout),
    );
    assert_eq!(
        only(r#"{"mcp":{"tools":{"command":"node","restart_limit":0}}}"#).restart_limit,
        0,
    );
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":"node","restart_limit":256}}}"#),
        Err(ConfigError::InvalidRestartLimit),
    );
}

#[test]
fn the_newer_environment_key_wins_over_the_one_it_replaced() {
    let config = only(r#"{"mcp":{"tools":{"command":"node","environment":{"A":"1"},"env":{"B":"2"}}}}"#);

    assert_eq!(
        config.env,
        vec![EnvVar {
            key: String::from("A"),
            value: String::from("1"),
        }],
    );
    assert_eq!(
        load(r#"{"mcp":{"tools":{"command":"node","env":{"A":1}}}}"#),
        Err(ConfigError::InvalidEnvironment),
    );
}

#[test]
fn an_oauth_block_that_names_a_secret_without_a_client_cannot_be_used() {
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "oauth":{"client_secret_env":"MCP_SECRET"}}}}"#
        ),
        Err(ConfigError::InvalidOAuth),
    );
    let config = only(
        r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
               "oauth":{"client_id":"trogonai","client_secret_env":"MCP_SECRET",
                        "scopes":["read","write"]}}}}"#,
    );
    let auth = config.auth.expect("the entry configures oauth");
    assert_eq!(auth.client_id.as_deref(), Some("trogonai"));
    assert_eq!(auth.scopes, vec![String::from("read"), String::from("write")]);
}

#[test]
fn an_oauth_resource_no_credential_could_be_filed_under_is_refused() {
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "oauth":{"resource":"http://mcp.example/api"}}}}"#
        ),
        Err(ConfigError::InvalidOAuth),
    );
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "oauth":{"client_metadata_url":"https://mcp.example/"}}}}"#
        ),
        Err(ConfigError::InvalidOAuth),
    );
    assert_eq!(
        load(
            r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/",
                   "oauth":{"issuer":"   "}}}}"#
        ),
        Err(ConfigError::InvalidOAuth),
    );
}

#[test]
fn a_remote_config_keeps_a_pinned_oauth_callback_port() {
    let config = only(
        r#"{"mcp":{"slack":{"type":"http","url":"https://mcp.slack.com/mcp",
               "oauth":{"client_id":"trogonai-client","callback_port":3118}}}}"#,
    );
    let auth = config.auth.expect("the entry configures oauth");
    assert_eq!(auth.client_id.as_deref(), Some("trogonai-client"));
    assert_eq!(auth.callback_port, Some(3118));
}

#[test]
fn a_profile_rejects_out_of_range_oauth_callback_ports() {
    let cases = [
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"callback_port":null}}}}"#,
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"callback_port":0}}}}"#,
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"callback_port":65536}}}}"#,
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"callback_port":"3118"}}}}"#,
    ];
    for json in cases {
        assert_eq!(load(json), Err(ConfigError::InvalidOAuth), "{json}");
    }
}

#[test]
fn every_server_keeps_the_place_the_person_gave_it() {
    let configs = load(r#"{"mcp":{"zed":{"command":"z"},"alpha":{"command":"a"},"mid":{"command":"m"}}}"#)
        .expect("three servers");

    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, vec!["zed", "alpha", "mid"]);
    assert!(find_config(&configs, "alpha").is_some());
    assert!(find_config(&configs, "beta").is_none());
}

#[test]
fn a_rewritten_profile_is_the_same_file_the_contract_would_have_written() {
    let configs = vec![
        ServerConfig {
            name: String::from("tools"),
            command: Some(String::from("node")),
            args: vec![String::from("server.js")],
            env: vec![EnvVar {
                key: String::from("A"),
                value: String::from("1"),
            }],
            ..ServerConfig::default()
        },
        ServerConfig {
            name: String::from("docs"),
            transport: McpTransport::Http,
            url: Some(String::from("https://mcp.example/api")),
            required: true,
            headers: vec![HttpHeader {
                name: String::from("x-trace"),
                value: String::from("on"),
            }],
            bearer_token_env: Some(String::from("MCP_TOKEN")),
            auth: Some(AuthConfig {
                issuer: Some(String::from("https://issuer.example")),
                scopes: vec![String::from("read")],
                ..AuthConfig::default()
            }),
            ..ServerConfig::default()
        },
    ];

    let rendered = render_config_json(&configs).expect("both servers name a target");
    assert_eq!(
        rendered,
        concat!(
            r#"{"mcp":{"tools":{"type":"local","command":["node","server.js"],"enabled":true,"#,
            r#""startup_timeout_ms":30000,"operation_timeout_ms":60000,"restart_limit":1,"#,
            r#""environment":{"A":"1"}},"#,
            r#""docs":{"type":"http","url":"https://mcp.example/api","enabled":true,"#,
            r#""required":true,"startup_timeout_ms":30000,"operation_timeout_ms":60000,"#,
            r#""headers":{"x-trace":"on"},"bearer_token_env":"MCP_TOKEN","#,
            r#""oauth":{"issuer":"https://issuer.example","scopes":["read"]}}}}"#,
        ),
    );
}

#[test]
fn what_was_written_back_reads_back_as_what_was_written() {
    let original = only(
        r#"{"mcp":{"docs":{"type":"sse","url":"https://mcp.example/events","enabled":false,
               "headers":{"x-trace":"on"},"header_env":{"x-token":"MCP_TOKEN"},
               "oauth":{"resource":"https://mcp.example/events","client_id":"trogonai"},
               "environment":{"A":"1"}}}}"#,
    );

    let rendered = render_config_json(std::slice::from_ref(&original)).expect("the server names a target");
    let reread = only(&rendered);

    assert_eq!(reread, original);
}

#[test]
fn a_configuration_that_names_no_target_is_never_written_as_one() {
    let configs = vec![ServerConfig::named("broken")];

    assert_eq!(render_config_json(&configs), Err(InvalidServerConfigError));
}

#[test]
fn a_command_handed_over_by_the_add_surface_becomes_a_stdio_server() {
    let config = config_from_command_vector("tools", &[String::from("node"), String::from("server.js")])
        .expect("a program to run");

    assert_eq!(config.command.as_deref(), Some("node"));
    assert_eq!(config.args, vec![String::from("server.js")]);
    assert!(config.enabled);
    assert_eq!(
        config_from_command_vector("tools", &[]),
        Err(ConfigError::MissingCommand),
    );
}

#[test]
fn a_server_name_is_a_word_and_not_a_path() {
    assert!(is_valid_server_name("local-tools_2"));
    assert!(!is_valid_server_name(""));
    assert!(!is_valid_server_name("../etc/passwd"));
    assert!(!is_valid_server_name("two words"));
}

#[test]
fn an_environment_variable_name_is_one_a_shell_would_accept() {
    assert!(is_valid_env_name("MCP_TOKEN"));
    assert!(is_valid_env_name("_private"));
    assert!(!is_valid_env_name(""));
    assert!(!is_valid_env_name("9lives"));
    assert!(!is_valid_env_name("MCP-TOKEN"));
}

#[test]
fn a_profile_document_accepts_the_mcpservers_alias() {
    let result = parse_profile_document(r#"{"mcpServers":{"local":{"command":"node","args":["server.js"]}}}"#)
        .expect("the alias parses");

    assert_eq!(result.configs.len(), 1);
    assert_eq!(result.configs[0].name, "local");
    assert_eq!(result.configs[0].command.as_deref(), Some("node"));
    assert!(result.diagnostic.is_none());
    assert!(result.mutation_allowed);
}

#[test]
fn parse_profile_json_returns_only_the_server_list() {
    let configs = parse_profile_json(r#"{"mcp":{"tools":{"command":"node","args":["server.js"]}}}"#)
        .expect("the document parses");

    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].name, "tools");
    assert_eq!(configs[0].command.as_deref(), Some("node"));
}

#[test]
fn a_profile_document_reports_an_ignored_nonempty_alias() {
    let result =
        parse_profile_document(r#"{"mcp":{"canonical":{"command":"one"}},"mcpServers":{"ignored":{"command":"two"}}}"#)
            .expect("the document parses");

    assert_eq!(result.configs.len(), 1);
    assert_eq!(result.configs[0].name, "canonical");
    assert_eq!(
        result.diagnostic.as_ref().map(|warning| warning.cause),
        Some(ProfileConfigWarningCause::IgnoredMcpServersAlias)
    );
    assert!(result.mutation_allowed);
}

#[test]
fn a_profile_document_blocks_suspicious_sibling_keys_beside_canonical_mcp() {
    let result = parse_profile_document(
            r#"{"mcp":{"canonical":{"command":"one"}},"MCP-Servers":{"shadow":{"command":"two"}},"metadata":{"owner":"team"}}"#,
        )
        .expect("the document parses");

    assert_eq!(result.configs.len(), 1);
    assert_eq!(
        result.diagnostic.as_ref().and_then(ProfileConfigWarning::key),
        Some("MCP-Servers")
    );
    assert!(!result.mutation_allowed);
}

#[test]
fn a_profile_document_reports_the_first_exact_server_like_unsupported_key() {
    let result = parse_profile_document(
            r#"{"metadata":{"entry":{"command":"ignored"}},"MCP-Servers":{"one":{"command":"node"}},"servers":{"two":{"url":"https://example.test/mcp"}}}"#,
        )
        .expect("the document parses");

    assert!(result.configs.is_empty());
    let warning = result.diagnostic.expect("a warning is kept");
    assert_eq!(warning.key(), Some("MCP-Servers"));
    assert_eq!(warning.additional_matches, 1);
    assert!(!result.mutation_allowed);
}

#[test]
fn a_profile_document_bounds_suspicious_key_scans() {
    let mut json = String::from('{');
    for index in 0..65 {
        if index > 0 {
            json.push(',');
        }
        write!(&mut json, "\"metadata{index}\":{{}}").expect("writing into a String cannot fail");
    }
    json.push('}');

    let result = parse_profile_document(&json).expect("the document parses");
    assert_eq!(
        result.diagnostic.as_ref().map(|warning| warning.cause),
        Some(ProfileConfigWarningCause::SuspiciousKeyScanIndeterminate)
    );
    assert!(!result.mutation_allowed);
}

#[test]
fn a_workload_grant_command_is_read_and_written_back() {
    let original = only(
        r#"{"mcp":{"tools":{"type":"http","url":"https://mcp.example/mcp",
               "oauth":{"scopes":["read"],"workload_grant_command":["wag-print","--agent","ci"]}}}}"#,
    );
    let auth = original.auth.clone().expect("the entry configures oauth");
    assert_eq!(auth.workload_grant_command, ["wag-print", "--agent", "ci"]);

    let rendered = render_config_json(std::slice::from_ref(&original)).expect("the server names a target");
    assert_eq!(only(&rendered), original);
}

#[test]
fn a_workload_grant_command_must_name_a_program() {
    let cases = [
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"workload_grant_command":[]}}}}"#,
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"workload_grant_command":[""]}}}}"#,
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"workload_grant_command":"wag-print"}}}}"#,
        r#"{"mcp":{"api":{"type":"http","url":"https://api.example.com/mcp","oauth":{"workload_grant_command":[1]}}}}"#,
    ];
    for json in cases {
        assert_eq!(load(json), Err(ConfigError::InvalidOAuth), "{json}");
    }
}
