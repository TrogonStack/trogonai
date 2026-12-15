//! Guest-driven coverage for the active `http-tool` role against a loopback
//! server, so nothing here reaches the internet.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::required_component;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::web::ToolNetworkCallKind;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::host_tools::ToolCall;
use trogonai_harness_wasmtime_host::http_service::{HostResolver, HttpGrant, HttpLimits, SentRequests};
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, LabelArgKind, PermissionTarget, Risk,
};
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use trogonai_harness_wasmtime_host::{
    HostToolCallContext, NativeBootstrapOptions, NativeToolRoles, NetworkGrant, StoreSelection, ToolComponentPath,
    engine, native_host_state,
};
use wasmtime::Engine;
use wasmtime::component::Component;

const NAME: &str = "web_fetch";
const PAGE: &str = "hello from the loopback page";
const BIG_BYTES: usize = 256 * 1024;

struct Server {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
    hosts: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&hits);
        let hosts = Arc::new(Mutex::new(Vec::new()));
        let seen_hosts = Arc::clone(&hosts);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let seen = Arc::clone(&seen);
                let seen_hosts = Arc::clone(&seen_hosts);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or_default().to_owned();
                    let host = text
                        .lines()
                        .find_map(|line| line.strip_prefix("host: ").or(line.strip_prefix("Host: ")))
                        .unwrap_or_default()
                        .to_owned();
                    seen_hosts.lock().expect("hosts").push(host);
                    seen.lock().expect("hits").push(path.clone());
                    let (head, body): (String, Vec<u8>) = match path.as_str() {
                        "/page" => (
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8".to_owned(),
                            PAGE.as_bytes().to_vec(),
                        ),
                        "/redirect" => (
                            "HTTP/1.1 302 Found\r\nLocation: /page\r\nContent-Type: text/plain".to_owned(),
                            Vec::new(),
                        ),
                        "/big" => (
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain".to_owned(),
                            vec![b'a'; BIG_BYTES],
                        ),
                        "/binary" => (
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png".to_owned(),
                            vec![0, 1, 2, 3],
                        ),
                        "/missing" => (
                            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain".to_owned(),
                            b"nothing here".to_vec(),
                        ),
                        _ => {
                            tokio::time::sleep(Duration::from_secs(60)).await;
                            return;
                        }
                    };
                    let response = format!("{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { port, hits, hosts }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().expect("hits").clone()
    }

    fn hosts(&self) -> Vec<String> {
        self.hosts.lock().expect("hosts").clone()
    }

    fn grant(&self) -> HttpGrant {
        HttpGrant::new(NetworkGrant::to_hosts(["127.0.0.1"])).with_cleartext()
    }
}

fn input(url: &str) -> String {
    serde_json::json!({ "url": url }).to_string()
}

fn call(input_json: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "r-session".to_owned(),
        turn: 1,
        call: "q-call".to_owned(),
        workspaces: Vec::new(),
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(30)),
        name: NAME.to_owned(),
        input_json: input_json.to_owned(),
    }
}

fn state() -> ToolRoleState {
    ToolRoleState::new(WorkspaceFileLimits::default())
}

fn built() -> anyhow::Result<Option<(Engine, Component)>> {
    let Some(path) = required_component("trogonai-http-tool.wasm") else {
        return Ok(None);
    };
    let engine = engine()?;
    let component =
        load_tool_component(&engine, &path).map_err(|error| anyhow::anyhow!("tool component load refused: {error}"))?;
    Ok(Some((engine, component)))
}

async fn run(state: ToolRoleState, url: &str) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built()? else {
        return Ok(None);
    };
    Ok(Some(
        describe_and_call(&engine, &component, state, call(&input(url))).await?,
    ))
}

fn content(run: &ToolRoleRun) -> &str {
    let outcome = run.outcome.as_ref().expect("the call succeeds");
    &outcome.content
}

fn refusal(run: ToolRoleRun) -> CallError {
    run.outcome.expect_err("the call must fail")
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn the_role_describes_itself_as_a_read_only_fetch_tool() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some(run) = run(
        state().with_http_policy(server.grant(), HttpLimits::default()),
        &server.url("/page"),
    )
    .await?
    else {
        return Ok(());
    };
    let definition = &run.definition;
    assert_eq!(definition.name, NAME);
    assert!(matches!(definition.risk, Risk::ReadOnly));
    assert!(matches!(definition.approval_policy, ApprovalPolicy::Standard));
    assert!(matches!(definition.presentation.activity, ActivityKind::Read));
    assert!(matches!(definition.permission_target, PermissionTarget::ToolName));
    assert!(matches!(definition.presentation.label_arg_kind, LabelArgKind::Url));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_granted_page_is_fetched_and_marked_untrusted() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some(run) = run(
        state().with_http_policy(server.grant(), HttpLimits::default()),
        &server.url("/page"),
    )
    .await?
    else {
        return Ok(());
    };
    let text = content(&run);
    assert!(text.contains(PAGE), "{text}");
    assert!(text.contains("<status>200</status>"), "{text}");
    assert!(text.contains("untrusted"), "{text}");
    assert_eq!(server.hits(), ["/page"]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn an_error_status_is_reported_as_an_error_result() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some(run) = run(
        state().with_http_policy(server.grant(), HttpLimits::default()),
        &server.url("/missing"),
    )
    .await?
    else {
        return Ok(());
    };
    let outcome = run.outcome.as_ref().expect("the call itself succeeds");
    assert!(outcome.is_error);
    assert!(outcome.content.contains("<status>404</status>"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_redirect_is_reported_and_never_followed() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some(run) = run(
        state().with_http_policy(server.grant(), HttpLimits::default()),
        &server.url("/redirect"),
    )
    .await?
    else {
        return Ok(());
    };
    assert!(content(&run).contains("<redirect>/page</redirect>"));
    assert_eq!(server.hits(), ["/redirect"]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn binary_content_is_counted_not_returned() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some(run) = run(
        state().with_http_policy(server.grant(), HttpLimits::default()),
        &server.url("/binary"),
    )
    .await?
    else {
        return Ok(());
    };
    let text = content(&run);
    assert!(text.contains("<binary_bytes>4</binary_bytes>"), "{text}");
    assert!(!text.contains("<content>"), "{text}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn every_request_the_guest_sends_is_written_down_by_the_host() -> anyhow::Result<()> {
    let server = Server::start().await;
    let sent = SentRequests::default();
    let mut state = state().with_http_policy(server.grant(), HttpLimits::default());
    state.http.set_sent(Arc::clone(&sent));
    let Some(_run) = run(state, &server.url("/missing")).await? else {
        return Ok(());
    };
    let sent = sent.lock().expect("a test lock is never poisoned");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].kind, ToolNetworkCallKind::WebFetch);
    assert_eq!(
        sent[0].status,
        Some(404),
        "an error status is still a request that went out"
    );
    assert_eq!(sent[0].failure, None);
    Ok(())
}

#[tokio::test]
async fn a_request_the_host_refused_to_send_is_not_written_down() -> anyhow::Result<()> {
    let server = Server::start().await;
    let sent = SentRequests::default();
    let mut state = state();
    state.http.set_sent(Arc::clone(&sent));
    let Some(_run) = run(state, &server.url("/page")).await? else {
        return Ok(());
    };
    assert!(sent.lock().expect("a test lock is never poisoned").is_empty());
    Ok(())
}

#[tokio::test]
async fn nothing_leaves_the_host_without_a_grant() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some(run) = run(state(), &server.url("/page")).await? else {
        return Ok(());
    };
    assert!(matches!(refusal(run), CallError::Denied(_)));
    assert!(server.hits().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_host_the_grant_does_not_name_is_refused() -> anyhow::Result<()> {
    let server = Server::start().await;
    let grant = HttpGrant::new(NetworkGrant::to_hosts(["docs.example"])).with_cleartext();
    let Some(run) = run(
        state().with_http_policy(grant, HttpLimits::default()),
        &server.url("/page"),
    )
    .await?
    else {
        return Ok(());
    };
    assert!(matches!(refusal(run), CallError::Denied(_)));
    assert!(server.hits().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn plain_http_is_refused_unless_cleartext_was_granted_for_a_named_host() -> anyhow::Result<()> {
    let server = Server::start().await;
    let https_only = HttpGrant::new(NetworkGrant::to_hosts(["127.0.0.1"]));
    let any_host = HttpGrant::new(NetworkGrant::any_host()).with_cleartext();
    for grant in [https_only, any_host] {
        let Some(run) = run(
            state().with_http_policy(grant, HttpLimits::default()),
            &server.url("/page"),
        )
        .await?
        else {
            return Ok(());
        };
        assert!(matches!(refusal(run), CallError::Denied(_)));
    }
    assert!(server.hits().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_private_address_is_refused_under_a_grant_to_every_host() -> anyhow::Result<()> {
    let server = Server::start().await;
    for url in [
        format!("https://127.0.0.1:{}/page", server.port),
        format!("https://localhost:{}/page", server.port),
        format!("https://[::1]:{}/page", server.port),
        format!("https://169.254.169.254:{}/latest", server.port),
    ] {
        let grant = HttpGrant::new(NetworkGrant::any_host());
        let Some(run) = run(state().with_http_policy(grant, HttpLimits::default()), &url).await? else {
            return Ok(());
        };
        assert!(matches!(refusal(run), CallError::Denied(_)), "{url}");
    }
    assert!(server.hits().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_response_past_the_byte_ceiling_is_cut_off_by_the_host() -> anyhow::Result<()> {
    let server = Server::start().await;
    let limits = HttpLimits {
        body_bytes: 64 * 1024,
        ..HttpLimits::default()
    };
    let Some(run) = run(state().with_http_policy(server.grant(), limits), &server.url("/big")).await? else {
        return Ok(());
    };
    match refusal(run) {
        CallError::Failed(message) => assert!(message.contains("read in full"), "{message}"),
        other => panic!("expected a failed read, got {other:?}"),
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_response_that_fits_the_ceiling_arrives_whole() -> anyhow::Result<()> {
    let server = Server::start().await;
    let limits = HttpLimits {
        body_bytes: BIG_BYTES,
        ..HttpLimits::default()
    };
    let Some(run) = run(state().with_http_policy(server.grant(), limits), &server.url("/big")).await? else {
        return Ok(());
    };
    assert!(content(&run).contains("<content>"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_server_that_never_answers_ends_at_the_wall_time() -> anyhow::Result<()> {
    let server = Server::start().await;
    let limits = HttpLimits {
        wall_time: Duration::from_millis(400),
        ..HttpLimits::default()
    };
    let started = Instant::now();
    let Some(run) = run(state().with_http_policy(server.grant(), limits), &server.url("/hang")).await? else {
        return Ok(());
    };
    assert!(matches!(refusal(run), CallError::Failed(_)));
    assert!(started.elapsed() < Duration::from_secs(10));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn cancelling_the_call_ends_a_request_in_flight() -> anyhow::Result<()> {
    let server = Server::start().await;
    let cancel = CancelToken::new();
    let state = state()
        .with_cancellation(cancel.clone())
        .with_http_policy(server.grant(), HttpLimits::default());
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    });
    let started = Instant::now();
    let Some(run) = run(state, &server.url("/hang")).await? else {
        return Ok(());
    };
    canceller.await?;
    assert!(matches!(refusal(run), CallError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(10));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn arguments_other_than_a_url_are_refused_before_any_request() -> anyhow::Result<()> {
    let server = Server::start().await;
    let Some((engine, component)) = built()? else {
        return Ok(());
    };
    for bad in [
        r#"{"url":"ftp://127.0.0.1/x"}"#.to_owned(),
        r#"{"url":"http://user:pw@127.0.0.1/x"}"#.to_owned(),
        format!(r#"{{"url":"{}","method":"POST"}}"#, server.url("/page")),
        "{}".to_owned(),
    ] {
        let run = describe_and_call(
            &engine,
            &component,
            state().with_http_policy(server.grant(), HttpLimits::default()),
            call(&bad),
        )
        .await?;
        assert!(matches!(refusal(run), CallError::InvalidArguments(_)), "{bad}");
    }
    assert!(server.hits().is_empty());
    Ok(())
}

fn artifact() -> Option<std::path::PathBuf> {
    required_component("trogonai-http-tool.wasm")
}

fn tool_call(url: &str) -> ToolCall {
    let input_json = input(url);
    ToolCall {
        session_id: "session".to_owned(),
        turn_id: 1,
        id: "q-call".to_owned(),
        name: NAME.to_owned(),
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        input_json,
        workspace_ids: Vec::new(),
        max_result_bytes: 1024 * 1024,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: trogonai_harness_wasmtime_host::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn startup_refuses_an_http_role_without_network_admission() -> anyhow::Result<()> {
    let Some(path) = artifact() else {
        return Ok(());
    };
    let error = NativeToolRoles::load_admitted(&[ToolComponentPath::new(path)?], None, None, None, None, None)
        .await
        .expect_err("a role that needs the network must be refused");
    assert!(format!("{error:#}").contains("--admit-network"), "{error:#}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn admission_without_a_network_grant_is_refused_at_startup() -> anyhow::Result<()> {
    let Some(path) = artifact() else {
        return Ok(());
    };
    let result = native_host_state(NativeBootstrapOptions {
        session_store: StoreSelection::Memory,
        oauth_store: StoreSelection::Memory,
        config_store: StoreSelection::Memory,
        prompt_history: StoreSelection::Memory,
        result_store: StoreSelection::Memory,
        admit_network: true,
        tool_components: vec![ToolComponentPath::new(path)?],
        ..NativeBootstrapOptions::default()
    })
    .await;
    let Err(error) = result else {
        panic!("admission without a grant must be refused");
    };
    assert!(format!("{error:#}").contains("--allow-network"), "{error:#}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn native_roles_serve_the_tool_and_keep_the_https_only_rule() -> anyhow::Result<()> {
    let Some(path) = artifact() else {
        return Ok(());
    };
    let server = Server::start().await;
    let grant = NetworkGrant::to_hosts(["127.0.0.1"]);
    let roles =
        NativeToolRoles::load_admitted(&[ToolComponentPath::new(path)?], None, None, Some(&grant), None, None).await?;
    assert!(roles.serves(NAME));
    let outcome = roles
        .call(
            tool_call(&server.url("/page")),
            HostToolCallContext {
                cancel: CancelToken::new(),
                deadline: Some(Duration::from_secs(10)),
                max_result_bytes: 1024 * 1024,
            },
        )
        .await;
    assert!(outcome.is_err(), "plain http must not leave through the native grant");
    assert!(server.hits().is_empty());
    Ok(())
}

struct ScriptedResolver {
    answers: Mutex<Vec<Vec<IpAddr>>>,
    lookups: Mutex<Vec<String>>,
}

impl ScriptedResolver {
    fn new(answers: Vec<Vec<IpAddr>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            lookups: Mutex::new(Vec::new()),
        })
    }

    fn lookups(&self) -> Vec<String> {
        self.lookups.lock().expect("lookups").clone()
    }
}

impl HostResolver for ScriptedResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move {
            self.lookups.lock().expect("lookups").push(host.to_owned());
            let mut answers = self.answers.lock().expect("answers");
            let answer = if answers.len() > 1 {
                answers.remove(0)
            } else {
                answers.first().cloned().unwrap_or_default()
            };
            Ok(answer.into_iter().map(|ip| SocketAddr::new(ip, port)).collect())
        })
    }
}

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const METADATA: IpAddr = IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254));
const PUBLIC: IpAddr = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn the_resolved_address_is_the_one_connected_to_and_the_host_is_kept() -> anyhow::Result<()> {
    let server = Server::start().await;
    let resolver = ScriptedResolver::new(vec![vec![LOOPBACK], vec![METADATA]]);
    let grant = HttpGrant::new(NetworkGrant::to_hosts(["pinned.test"])).with_cleartext();
    let url = format!("http://pinned.test:{}/page", server.port);
    let state = state()
        .with_http_policy(grant, HttpLimits::default())
        .with_http_resolver(resolver.clone());
    let Some(run) = run(state, &url).await? else {
        return Ok(());
    };
    assert!(content(&run).contains(PAGE));
    assert_eq!(resolver.lookups(), ["pinned.test"]);
    assert_eq!(server.hits(), ["/page"]);
    assert_eq!(server.hosts(), [format!("pinned.test:{}", server.port)]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_name_that_resolves_to_a_private_address_is_refused_without_connecting() -> anyhow::Result<()> {
    let server = Server::start().await;
    for answer in [
        vec![LOOPBACK],
        vec![METADATA],
        vec![PUBLIC, LOOPBACK],
        vec![LOOPBACK, PUBLIC],
    ] {
        let resolver = ScriptedResolver::new(vec![answer.clone()]);
        let grant = HttpGrant::new(NetworkGrant::any_host());
        let state = state()
            .with_http_policy(grant, HttpLimits::default())
            .with_http_resolver(resolver.clone());
        let url = format!("https://rebind.example:{}/page", server.port);
        let Some(run) = run(state, &url).await? else {
            return Ok(());
        };
        assert!(matches!(refusal(run), CallError::Denied(_)), "{answer:?}");
        assert_eq!(resolver.lookups(), ["rebind.example"]);
    }
    assert!(server.hits().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-http-tool.wasm")]
#[tokio::test]
async fn a_public_answer_is_connected_to_and_never_looked_up_again() -> anyhow::Result<()> {
    let server = Server::start().await;
    let resolver = ScriptedResolver::new(vec![vec![PUBLIC], vec![LOOPBACK]]);
    let grant = HttpGrant::new(NetworkGrant::any_host());
    let limits = HttpLimits {
        wall_time: Duration::from_millis(500),
        ..HttpLimits::default()
    };
    let state = state()
        .with_http_policy(grant, limits)
        .with_http_resolver(resolver.clone());
    let url = format!("https://rebind.example:{}/page", server.port);
    let Some(run) = run(state, &url).await? else {
        return Ok(());
    };
    assert!(matches!(refusal(run), CallError::Failed(_)));
    assert_eq!(resolver.lookups(), ["rebind.example"]);
    assert!(server.hits().is_empty());
    Ok(())
}
