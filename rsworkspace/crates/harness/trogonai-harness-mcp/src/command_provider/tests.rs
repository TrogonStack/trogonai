use futures_executor::block_on;

use super::*;
use trogonai_harness_host::MapEnvironment;

struct Fixture;

impl ServerCatalog for Fixture {
    fn list_servers_and_tools(&self) -> Result<String, ProviderError> {
        Ok("servers\n".to_owned())
    }
}

struct ListProvider;

#[async_trait(?Send)]
impl Provider for ListProvider {
    async fn handle(&self, rest: &str, request: &Request<'_>) -> Result<Outcome, ProviderError> {
        assert_eq!(rest, "list");
        Ok(Outcome::shown(Display::Block(
            request.catalog.list_servers_and_tools()?,
        )))
    }
}

#[test]
fn automatic_login_requires_a_local_browser_environment() {
    assert_eq!(
        automatic_browser_available(&MapEnvironment::new()),
        cfg!(target_os = "macos")
    );
    assert!(automatic_browser_available(
        &MapEnvironment::new().with("DISPLAY", "fixture-display")
    ));
    assert!(automatic_browser_available(
        &MapEnvironment::new().with("WAYLAND_DISPLAY", "fixture-display")
    ));
    for name in [
        "TROGONAI_AGENT_NO_OPEN_BROWSER",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
    ] {
        assert!(!automatic_browser_available(
            &MapEnvironment::new().with("DISPLAY", "fixture-display").with(name, "")
        ));
    }
}

#[test]
fn add_policy_does_not_become_a_server_or_a_child_argument() {
    let request = parse_add_request(&[
        "--profile",
        "--no-login",
        "--transport",
        "http",
        "docs",
        "https://example.test/mcp",
    ])
    .unwrap();
    assert!(!request.login_after);
    assert!(matches!(request.intent, AddIntent::Http { name, .. } if name == "docs"));
    let request = parse_add_request(&["docs", "https://example.test/mcp", "--global"]).unwrap();
    assert!(request.login_after);
    assert!(matches!(request.intent, AddIntent::Http { .. }));
    let request = parse_add_request(&["child", "--", "server", "--no-login", "--global"]).unwrap();
    assert!(matches!(request.intent, AddIntent::Local { args, .. } if args == ["--no-login", "--global"]));
    assert_eq!(
        parse_add_request(&["--project", "docs", "https://example.test/mcp"]),
        Err(AddIntentError::Usage)
    );
    assert_eq!(
        parse_add_request(&["--workspace", "docs", "https://example.test/mcp"]),
        Err(AddIntentError::Usage)
    );
    assert_eq!(
        parse_add_request(&["--unknown", "docs", "https://example.test/mcp"]),
        Err(AddIntentError::Usage)
    );
}

#[test]
fn mcp_command_provider_delegates_requests_and_returns_owned_display_text() {
    let fixture = Fixture;
    let request = Request::new(&fixture);

    let outcome = block_on(ListProvider.handle("list", &request)).expect("the fixture answers");

    assert_eq!(outcome.display, Display::Block("servers\n".to_owned()));
    assert!(!outcome.reload);
    assert!(!outcome.report_reload);
}

#[test]
fn a_capability_nobody_wired_up_is_absent_rather_than_failing() {
    let fixture = Fixture;
    let request = Request::new(&fixture);

    assert!(request.authentication.is_none());
    assert!(request.features.is_none());
    assert_eq!(
        request.catalog.summarize_servers(),
        Ok(None),
        "no summary falls back to the full listing"
    );
}

#[test]
fn an_unwired_method_of_a_wired_capability_says_so() {
    struct AuthenticateOnly;
    #[async_trait(?Send)]
    impl ServerAuthentication for AuthenticateOnly {
        async fn authenticate_server(&self, name: &str) -> Result<AuthenticationStart, ProviderError> {
            assert_eq!(name, "plain");
            Ok(AuthenticationStart::Started)
        }
    }

    let authentication = AuthenticateOnly;

    assert_eq!(
        block_on(authentication.authenticate_server("plain")),
        Ok(AuthenticationStart::Started)
    );
    assert_eq!(authentication.logout_server("plain"), Err(ProviderError::Unsupported));
}

#[test]
fn mcp_add_intent_parses_local_and_http_argv() {
    let local = parse_add_intent(&["fixture", "node", "server.js", "--stdio"]).expect("local");
    assert!(matches!(
        local,
        AddIntent::Local {
            name,
            command,
            args
        } if name == "fixture" && command == "node" && args == ["server.js", "--stdio"]
    ));

    let remote = parse_add_intent(&["--transport", "http", "docs", "https://example.test/mcp"]).expect("remote");
    assert!(matches!(
        remote,
        AddIntent::Http { name, url }
            if name == "docs" && url == "https://example.test/mcp"
    ));

    let slack = parse_add_intent(&[
        "--preset",
        "slack",
        "--client-secret-env",
        "SLACK_APP_SECRET",
        "--client-id",
        "app-id",
        "--callback-port",
        "43127",
    ])
    .expect("explicit Slack preset");
    assert!(matches!(
        slack,
        AddIntent::Slack {
            client_id,
            client_secret_env,
            callback_port: Some(43127)
        } if client_id == "app-id" && client_secret_env == "SLACK_APP_SECRET"
    ));

    assert!(matches!(
        parse_add_intent(&["slack", "my-custom-server", "--stdio"]),
        Ok(AddIntent::Local { name, command, args })
            if name == "slack" && command == "my-custom-server" && args == ["--stdio"]
    ));
}

#[test]
fn mcp_add_intent_rejects_invalid_syntax_names_and_urls() {
    assert_eq!(parse_add_intent(&[]), Err(AddIntentError::Usage));
    assert_eq!(parse_add_intent(&["only-name"]), Err(AddIntentError::Usage));
    assert_eq!(
        parse_add_intent(&["--transport", "sse", "docs", "https://example.test/mcp"]),
        Err(AddIntentError::Usage)
    );
    assert_eq!(
        parse_add_intent(&["bad/name", "node"]),
        Err(AddIntentError::InvalidServerName)
    );
    assert_eq!(
        parse_add_intent(&["--transport", "http", "docs", "file:///tmp/socket"]),
        Err(AddIntentError::InvalidUrl)
    );
    assert_eq!(
        parse_add_intent(&[
            "--preset",
            "slack",
            "--client-id",
            "app-id",
            "--client-secret-env",
            "not valid",
        ]),
        Err(AddIntentError::InvalidSlackOAuth)
    );
    assert_eq!(
        parse_add_intent(&[
            "--preset",
            "slack",
            "--client-id",
            "app-id",
            "--client-secret-env",
            "SLACK_SECRET",
            "--callback-port",
            "0",
        ]),
        Err(AddIntentError::InvalidSlackOAuth)
    );
}

#[test]
fn a_logout_reports_removal_and_revocation_separately() {
    let outcome = LogoutResult {
        removed: true,
        revocation_failed: true,
    };

    assert!(outcome.removed);
    assert!(
        outcome.revocation_failed,
        "credentials this machine forgot may still be live at the server"
    );
    assert_eq!(
        LogoutResult::default(),
        LogoutResult {
            removed: false,
            revocation_failed: false,
        }
    );
}
