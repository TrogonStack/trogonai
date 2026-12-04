use super::*;

/// Reads `servers` as the `mcpServers` of a version 2 `session/new`.
fn parse_v2(servers: &str) -> Result<Vec<ServerConfig>, ParseError> {
    parse(
        ProtocolVersion::V2,
        Some(&format!(r#"{{"cwd":"/tmp","mcpServers":{servers}}}"#)),
    )
}

#[test]
fn a_version_two_server_names_its_transport() {
    assert_eq!(
        parse_v2(r#"[{"name":"fixture","command":"/bin/server","args":[],"env":[]}]"#),
        Err(ParseError::MissingTransport)
    );

    let configs = parse_v2(
            r#"[{"type":"stdio","name":"fixture","command":"/bin/server","args":["--flag"],"env":[{"name":"TOKEN","value":"secret"}]}]"#,
        )
        .expect("a tagged stdio server");
    assert_eq!(configs[0].stdio_command(), Ok("/bin/server"));
    assert_eq!(configs[0].args, ["--flag"]);
    assert_eq!(configs[0].env.len(), 1);
}

#[test]
fn a_version_two_server_may_leave_out_an_empty_list() {
    let stdio = parse_v2(r#"[{"type":"stdio","name":"local","command":"/bin/server"}]"#)
        .expect("a stdio server without args or env");
    assert!(stdio[0].args.is_empty() && stdio[0].env.is_empty());

    let http = parse_v2(r#"[{"type":"http","name":"remote","url":"https://example.test/mcp"}]"#)
        .expect("an http server without headers");
    assert_eq!(http[0].transport, McpTransport::Http);
    assert!(http[0].headers.is_empty());

    // Version 1 still requires every list.
    assert_eq!(
        parse(
            ProtocolVersion::V1,
            Some(r#"{"mcpServers":[{"name":"local","command":"/bin/server"}]}"#)
        ),
        Err(ParseError::MissingArgs)
    );
}

#[test]
fn version_two_has_no_sse_transport_and_no_relative_command() {
    assert_eq!(
        parse_v2(r#"[{"type":"sse","name":"legacy","url":"https://example.test/sse","headers":[]}]"#),
        Err(ParseError::InvalidTransport)
    );
    assert_eq!(
        parse_v2(r#"[{"type":"acp","name":"inline","id":"x"}]"#),
        Err(ParseError::InvalidTransport)
    );
    assert_eq!(
        parse_v2(r#"[{"type":"stdio","name":"local","command":"node"}]"#),
        Err(ParseError::CommandNotAbsolute)
    );
}

#[test]
fn a_stdio_server_keeps_every_field_the_client_sent() {
    let configs = parse(ProtocolVersion::V1, Some(
            r#"{"cwd":"/tmp","mcpServers":[{"name":"fixture","command":"/usr/bin/node","args":["server.mjs","--flag"],"env":[{"name":"TOKEN","value":"secret"}]}]}"#,
        ))
        .expect("the fixture is a well formed stdio server");

    assert_eq!(configs.len(), 1);
    let config = &configs[0];
    assert_eq!(config.name, "fixture");
    assert_eq!(config.stdio_command(), Ok("/usr/bin/node"));
    assert_eq!(config.args, ["server.mjs", "--flag"]);
    assert_eq!(config.env[0].key, "TOKEN");
    assert_eq!(config.env[0].value, "secret");
    assert_eq!(
        (config.source, config.scope, config.required),
        (ConfigSource::Acp, ConfigScope::AcpSession, true),
        "every server a client names is one the session may not proceed without"
    );
}

#[test]
fn duplicate_server_names_are_refused_by_new_and_resume_parsing() {
    let params = r#"{"mcpServers":[{"name":"fixture","command":"/bin/first","args":[],"env":[]},{"type":"http","name":"fixture","url":"https://example.test/mcp","headers":[]}]}"#;

    for parse_list in [parse, parse_resume] {
        let error = parse_list(ProtocolVersion::V1, Some(params)).expect_err("duplicate names must not reach startup");
        assert_eq!(error.to_string(), "Duplicate MCP server name: fixture");
    }
}

#[test]
fn distinct_server_names_preserve_case_and_order() {
    let configs = parse(ProtocolVersion::V1, Some(
            r#"{"mcpServers":[{"name":"fixture","command":"/bin/first","args":[],"env":[]},{"name":"Fixture","command":"/bin/second","args":[],"env":[]}]}"#,
        ))
        .expect("server names retain their exact identity");

    assert_eq!(
        configs.iter().map(|config| config.name.as_str()).collect::<Vec<_>>(),
        ["fixture", "Fixture"]
    );
}

#[test]
fn an_empty_list_is_authoritative_rather_than_absent() {
    assert!(
        parse(ProtocolVersion::V1, Some(r#"{"mcpServers":[]}"#))
            .expect("an empty array parses")
            .is_empty()
    );
}

#[test]
fn an_omitted_list_means_no_servers_rather_than_unchanged() {
    assert!(
        parse(ProtocolVersion::V1, Some("{}"))
            .expect("an object with no list parses")
            .is_empty()
    );
    assert!(
        parse_resume(ProtocolVersion::V1, Some(r#"{"sessionId":"session","cwd":"/tmp"}"#))
            .expect("a resume with no list parses")
            .is_empty()
    );
    assert_eq!(
        parse_resume(
            ProtocolVersion::V1,
            Some(r#"{"sessionId":"session","cwd":"/tmp","mcpServers":null}"#)
        ),
        Err(ParseError::InvalidMcpServers),
        "a null list is a malformed list, not an omitted one"
    );
}

#[test]
fn every_malformed_stdio_field_is_named_back_to_the_client() {
    let cases: [(Option<&str>, ParseError); 12] = [
        (None, ParseError::MissingParams),
        (Some("[]"), ParseError::InvalidParams),
        (Some(r#"{"mcpServers":{}}"#), ParseError::InvalidMcpServers),
        (Some(r#"{"mcpServers":[null]}"#), ParseError::InvalidMcpServer),
        (Some(r#"{"mcpServers":[{}]}"#), ParseError::MissingServerName),
        (Some(r#"{"mcpServers":[{"name":""}]}"#), ParseError::InvalidServerName),
        (Some(r#"{"mcpServers":[{"name":"x"}]}"#), ParseError::MissingCommand),
        (
            Some(r#"{"mcpServers":[{"name":"x","command":"node","args":[],"env":[]}]}"#),
            ParseError::CommandNotAbsolute,
        ),
        (
            Some(r#"{"mcpServers":[{"name":"x","command":"/bin/x","env":[]}]}"#),
            ParseError::MissingArgs,
        ),
        (
            Some(r#"{"mcpServers":[{"name":"x","command":"/bin/x","args":[1],"env":[]}]}"#),
            ParseError::InvalidArgs,
        ),
        (
            Some(r#"{"mcpServers":[{"name":"x","command":"/bin/x","args":[]}]}"#),
            ParseError::MissingEnv,
        ),
        (
            Some(r#"{"mcpServers":[{"name":"x","command":"/bin/x","args":[],"env":[{"name":"TOKEN","value":1}]}]}"#),
            ParseError::InvalidEnv,
        ),
    ];

    for (json, expected) in cases {
        assert_eq!(parse(ProtocolVersion::V1, json), Err(expected), "reading {json:?}");
    }
}

#[test]
fn a_remote_server_keeps_its_endpoint_and_headers() {
    let configs = parse(ProtocolVersion::V1, Some(
            r#"{"mcpServers":[{"type":"http","name":"remote","url":"https://example.test/mcp","headers":[{"name":"Authorization","value":"Bearer secret"}]}]}"#,
        ))
        .expect("the fixture is a well formed http server");

    assert_eq!(configs.len(), 1);
    let config = &configs[0];
    assert_eq!(config.transport, McpTransport::Http);
    assert_eq!(config.name, "remote");
    assert_eq!(config.remote_url(), Ok("https://example.test/mcp"));
    assert_eq!(config.headers[0].name, "Authorization");
    assert_eq!(config.headers[0].value, "Bearer secret");
}

#[test]
fn the_deprecated_transport_is_still_read_as_itself() {
    let configs = parse(ProtocolVersion::V1, Some(
            r#"{"mcpServers":[{"type":"sse","name":"legacy","url":"https://example.test/sse","headers":[{"name":"X-Workspace","value":"one"}]}]}"#,
        ))
        .expect("the fixture is a well formed sse server");

    assert_eq!(configs.len(), 1);
    let config = &configs[0];
    assert_eq!(
        config.transport,
        McpTransport::Sse,
        "an sse server is not quietly upgraded to http"
    );
    assert_eq!(config.remote_url(), Ok("https://example.test/sse"));
    assert_eq!(config.headers[0].name, "X-Workspace");
}

#[test]
fn a_remote_server_trogonai_will_not_talk_to_is_refused() {
    assert_eq!(
        parse(
            ProtocolVersion::V1,
            Some(r#"{"mcpServers":[{"type":"http","name":"remote","url":"https://example.test"}]}"#)
        ),
        Err(ParseError::MissingHeaders),
    );
    assert_eq!(
        parse(
            ProtocolVersion::V1,
            Some(r#"{"mcpServers":[{"type":"http","name":"remote","url":"http://example.test","headers":[]}]}"#)
        ),
        Err(ParseError::InvalidUrl),
        "plaintext to somewhere other than loopback is not an endpoint"
    );
    assert_eq!(
        parse(
            ProtocolVersion::V1,
            Some(
                r#"{"mcpServers":[{"type":"http","name":"remote","url":"https://example.test","headers":[{"name":"Mcp-Method","value":"override"}]}]}"#
            )
        ),
        Err(ParseError::InvalidHeaders),
        "a client may not set the headers the transport speaks with"
    );
    assert_eq!(
        parse(
            ProtocolVersion::V1,
            Some(
                r#"{"mcpServers":[{"type":"sse","name":"remote","url":"https://example.test","headers":[{"name":"MCP-Session-Id","value":"override"}]}]}"#
            )
        ),
        Err(ParseError::InvalidHeaders),
    );
    assert_eq!(
        parse(
            ProtocolVersion::V1,
            Some(r#"{"mcpServers":[{"type":"grpc","name":"remote","url":"https://example.test"}]}"#)
        ),
        Err(ParseError::InvalidTransport),
    );
}

#[test]
fn the_message_a_client_is_shown_names_the_field_at_fault() {
    assert_eq!(ParseError::MissingParams.to_string(), "Missing params");
    assert_eq!(
        ParseError::CommandNotAbsolute.to_string(),
        "MCP server command must be an absolute executable path"
    );
    assert_eq!(
        ParseError::InvalidUrl.to_string(),
        "MCP server url must be a valid HTTPS or explicit loopback HTTP endpoint"
    );
}
