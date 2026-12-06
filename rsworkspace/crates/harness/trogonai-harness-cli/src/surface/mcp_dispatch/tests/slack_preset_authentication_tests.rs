//! Unit tests for the `surface::mcp_dispatch::tests` module.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};

use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, LaunchOutcome, MapEnvironment, NoSecretStore, PrivateDirHandle, Timer};
use trogonai_harness_mcp::config_store::SLACK_ENDPOINT;

use super::*;
use crate::ask::mcp_seams::AskMcpSeams;

const PROFILE: &str = "/tmp/test-home/.trogonai-agent/mcp.json";
const SECRET: &str = "fixture-app-secret";
const ACCESS: &str = "fixture-access-token";

/// A browser that completes or declines the consent page by
/// following the redirect trogonai asked for back to its loopback socket.
struct ConsentingBrowser {
    grant: &'static str,
}

#[async_trait]
impl UrlOpener for ConsentingBrowser {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        let port: u16 = query_value(target, "redirect_uri")
            .strip_prefix("http%3A%2F%2F127.0.0.1%3A")
            .and_then(|rest| rest.strip_suffix("%2Fcallback"))
            .expect("the redirect names the loopback socket")
            .parse()
            .expect("a port");
        let request = format!(
            "GET /callback?{}&state={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            self.grant,
            query_value(target, "state")
        );
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
                .expect("the loopback socket is listening");
            stream.write_all(request.as_bytes()).expect("redirect sent");
            let mut reply = String::new();
            let _ = stream.read_to_string(&mut reply);
        });
        LaunchOutcome::Opened
    }
}

fn query_value<'url>(url: &'url str, name: &str) -> &'url str {
    let query = url.split_once('?').expect("a query").1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .expect("the parameter is present")
}

fn resource_metadata() -> ScriptedReply {
    ScriptedReply::json(&format!(
        r#"{{"resource":"{SLACK_ENDPOINT}",
                    "authorization_servers":["https://issuer.fixture.test"]}}"#
    ))
}

fn issuer_metadata() -> ScriptedReply {
    ScriptedReply::json(
        r#"{"issuer":"https://issuer.fixture.test",
                    "authorization_endpoint":"https://issuer.fixture.test/authorize",
                    "token_endpoint":"https://issuer.fixture.test/token",
                    "code_challenge_methods_supported":["S256"],
                    "token_endpoint_auth_methods_supported":["client_secret_post"],
                    "grant_types_supported":["authorization_code","refresh_token"]}"#,
    )
}

fn issued() -> ScriptedReply {
    ScriptedReply::json(&format!(
        r#"{{"access_token":"{ACCESS}","token_type":"Bearer",
                    "expires_in":3600,"scope":"search:read"}}"#
    ))
}

fn mcp_reply(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

fn described() -> ScriptedReply {
    mcp_reply(
        r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{}},"serverInfo":{"name":"slack fixture","version":"1.0"}}}"#,
    )
}

fn catalog() -> ScriptedReply {
    mcp_reply(
        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"search_messages","inputSchema":{"type":"object"}},{"name":"send_message","inputSchema":{"type":"object"}}]}}"#,
    )
}

fn unauthorized() -> ScriptedReply {
    ScriptedReply::new(401).header(
        "www-authenticate",
        r#"Bearer resource_metadata="https://mcp.slack.com/.well-known/oauth-protected-resource/mcp""#,
    )
}

struct Fixture {
    files: Arc<MemoryFileSystem>,
    http: Arc<ScriptedTransport>,
    home: Arc<MemoryPrivateDir>,
    sink: Rc<RefCell<Vec<String>>>,
    deps: RunDeps,
    config: super::super::super::test_config::TestConfigDeps,
}

impl Fixture {
    pub fn new(http: ScriptedTransport) -> Self {
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut deps = recording_deps(Rc::clone(&sink));
        deps.load_startup_state_without_credentials =
            Rc::new(super::super::super::test_config::stub_load_startup_state_without_credentials);
        Self {
            files: Arc::new(MemoryFileSystem::new()),
            http: Arc::new(http),
            home: MemoryPrivateDir::new(),
            sink,
            deps,
            config: super::super::super::test_config::TestConfigDeps::new(),
        }
    }

    fn run(&self, grant: &'static str, args: &[&str]) -> RunResult {
        self.sink.borrow_mut().clear();
        let resolver = self.config.credential_resolver();
        let mut cfg = self.config.config(&resolver);
        let files = Arc::clone(&self.files);
        cfg.add_mcp_profile_server = Rc::new(move |intent| {
            futures_executor::block_on(add_profile_server_at_path(files.as_ref(), Path::new(PROFILE), intent))
                .map_err(|error| error.to_string())
        });
        let files = Arc::clone(&self.files);
        cfg.load_mcp_runtime = Arc::new(move |capabilities| {
            crate::entry::load_native_mcp_runtime(
                Arc::clone(&files) as Arc<dyn FileSystem>,
                PathBuf::from(PROFILE),
                capabilities,
            )
        });
        cfg.environment = Arc::new(MapEnvironment::new().with("SLACK_APP_SECRET", SECRET));
        cfg.url_opener = Box::new(ConsentingBrowser { grant });
        let clock = FixedClock::new();
        cfg.mcp_seams = Rc::new(AskMcpSeams::new(
            Arc::clone(&self.home) as Arc<dyn PrivateDirHandle>,
            Arc::clone(&self.http) as Arc<dyn HttpTransport>,
            Arc::new(NoSecretStore),
            Arc::new(clock.clone()) as Arc<dyn Clock>,
            Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
            Arc::new(FixedEntropy::repeating([7])),
            "0.0.0",
        ));
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        run_top_level_mcp(&args, &cfg, &self.deps)
    }

    fn output(&self) -> String {
        self.sink.borrow().concat()
    }

    fn add_preset(&self) {
        assert_eq!(
            self.run(
                "",
                &[
                    "add",
                    "--preset",
                    "slack",
                    "--client-id",
                    "registered-app-id",
                    "--client-secret-env",
                    "SLACK_APP_SECRET",
                ],
            ),
            RunResult::HandledSuccess
        );
        assert!(
            self.output()
                .contains("Run `trogonai-agent mcp auth slack` to authenticate the Slack app.")
        );
    }
}

fn form(request: &trogonai_harness_host::HttpRequest) -> String {
    String::from_utf8(request.body.as_ref().expect("a body").to_vec()).expect("text")
}

fn bearer(request: &trogonai_harness_host::HttpRequest) -> Option<&str> {
    request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.as_str())
}

#[test]
fn an_authenticated_slack_preset_lists_its_tools_as_ready() {
    let fixture = Fixture::new(
        ScriptedTransport::new()
            .answering(unauthorized())
            .answering(resource_metadata())
            .answering(issuer_metadata())
            .answering(issued())
            .answering(described())
            .answering(catalog()),
    );
    fixture.add_preset();

    assert_eq!(
        fixture.run("code=fixture-grant", &["auth", "slack", "--open"]),
        RunResult::HandledSuccess
    );
    assert!(
        fixture.output().ends_with("Authenticated MCP server 'slack'.\n"),
        "{}",
        fixture.output()
    );

    assert_eq!(fixture.run("", &["list", "--connect"]), RunResult::HandledSuccess);
    let listing = fixture.output();
    assert!(
        listing.contains("  slack source=")
            && listing.contains("state=ready auth=authenticated status=ready")
            && listing.contains("tools=2 "),
        "{listing}"
    );
    assert!(!listing.contains(ACCESS) && !listing.contains(SECRET));

    let sent = fixture.http.sent();
    assert_eq!(sent.len(), 6);
    assert!(sent[1].url.starts_with("https://mcp.slack.com/.well-known/"));
    assert_eq!(sent[3].url, "https://issuer.fixture.test/token");
    let exchange = form(&sent[3]);
    assert!(exchange.contains("client_id=registered-app-id"), "{exchange}");
    assert!(exchange.contains(&format!("client_secret={SECRET}")), "{exchange}");
    assert!(exchange.contains("code=fixture-grant"), "{exchange}");
    for request in &sent[4..] {
        assert_eq!(request.url, SLACK_ENDPOINT);
        assert_eq!(bearer(request), Some(format!("Bearer {ACCESS}").as_str()));
    }
}

#[test]
fn a_fresh_process_asks_the_server_for_its_challenge_before_signing_in() {
    let fixture = Fixture::new(
        ScriptedTransport::new()
            .answering(unauthorized())
            .answering(resource_metadata())
            .answering(issuer_metadata())
            .answering(issued()),
    );
    fixture.add_preset();

    assert_eq!(
        fixture.run("code=fixture-grant", &["auth", "slack", "--open"]),
        RunResult::HandledSuccess,
        "{}",
        fixture.output()
    );
    let sent = fixture.http.sent();
    assert_eq!(sent[0].url, SLACK_ENDPOINT);
    assert_eq!(
        sent[1].url,
        "https://mcp.slack.com/.well-known/oauth-protected-resource/mcp"
    );
}

#[test]
fn a_declined_slack_authorization_stores_nothing_and_lists_no_tools() {
    let fixture = Fixture::new(
        ScriptedTransport::new()
            .answering(unauthorized())
            .answering(resource_metadata())
            .answering(issuer_metadata())
            .answering(unauthorized()),
    );
    fixture.add_preset();

    assert_eq!(
        fixture.run("error=access_denied", &["auth", "slack", "--open"]),
        RunResult::HandledFailure
    );
    let output = fixture.output();
    assert!(output.starts_with("Open this URL to authenticate the MCP server:\n"));
    assert!(output.contains("\n\nWaiting for browser authorization...\n"));
    assert!(output.ends_with("trogonai-agent mcp auth failed: McpAuthorizationFailed.\n"));
    assert!(!output.contains(ACCESS) && !output.contains(SECRET));
    assert_eq!(fixture.http.sent().len(), 3, "no token was exchanged");

    assert_eq!(fixture.run("", &["list", "--connect"]), RunResult::HandledSuccess);
    let listing = fixture.output();
    assert!(listing.contains("status=needs_auth"), "{listing}");
    assert!(!listing.contains("status=ready"), "{listing}");
    assert_eq!(bearer(&fixture.http.sent()[3]), None);
}
