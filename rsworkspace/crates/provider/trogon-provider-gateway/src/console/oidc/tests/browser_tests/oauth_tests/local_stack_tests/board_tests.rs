//! Runs the Console's Board acceptance suite against real services: the Board server, NATS, SpiceDB, both relay
//! authentication modes, a Console server in front of each, one more that also takes API tokens, and the sandbox stack
//! behind the terminal.
//!
//! The suite itself is `tsworkspace/apps/console/src/features/board/acceptance`. This side only starts the services
//! and says who should be able to do what.
use super::super::super::api_token_tests::api_tokens;
use super::*;
use crate::console::{authentication::Authenticator, proxy_router};
use a2a_auth_callout::credentials::oidc::JwksOidcVerifier;
use axum::{Json, routing::put};
use board_issuer::{BoardIssuer, Registration};
use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command as StdCommand, ExitStatus},
    sync::Mutex,
};
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_nats::test_support::{JetStreamTestServer, process_lifeline};
use trogon_std::DockerContainer;

const BOARD_AUDIENCE: &str = "board";
/// Where Board asks the worker that runs a task whether it is alive.
const LIVE_RUN_PROBES: &str = "trogonai.board.live_run.v1.probe.>";
const SPICEDB_IMAGE: &str = "authzed/spicedb:v1.53.0";

/// Names the Console that takes API tokens. That mode is only for deployments, so it refuses a loopback name.
const HOSTED: &str = "console.example";

/// Administers the tenant, and so creates the board the suite uses.
const OWNER: &str = "owner.example";
/// A contributor to the tenant, which only caps what the board's own grants can give.
const MEMBER: &str = "member.example";
/// Holds the owner's memberships, but only as the identity this subject would have in another tenant.
const VISITOR: &str = "visitor.example";

/// A child that is asked to stop, so one that supervises its own children takes them down with it.
struct Service {
    name: &'static str,
    process: Child,
}

impl Service {
    fn spawn(name: &'static str, command: &mut Command) -> Self {
        let process = command.stdin(Stdio::null()).spawn();
        Self {
            name,
            process: process.unwrap_or_else(|error| panic!("cannot start {name}: {error}")),
        }
    }

    fn terminate(&self) {
        if let Some(pid) = self.process.id() {
            let _ = StdCommand::new("kill").args(["-TERM", &pid.to_string()]).status();
        }
    }

    /// Waits for a line on stdout, then keeps draining the pipe so the child never blocks on it.
    async fn announces(&mut self, ready: &str, within: Duration) {
        let mut lines = BufReader::new(self.process.stdout.take().unwrap()).lines();
        let announced = tokio::time::timeout(within, async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.contains(ready) {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(announced, Ok(true), "{} did not become ready", self.name);
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    }

    async fn stop(mut self) {
        self.terminate();
        let stopped = tokio::time::timeout(Duration::from_secs(30), self.process.wait()).await;
        assert!(stopped.is_ok(), "{} did not stop", self.name);
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// A binary cargo built beside this test. The check task builds them before it runs this test.
fn binary(name: &str) -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let mut candidates = test.ancestors().map(|directory| directory.join(name));
    candidates
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("build {name} before this test: mise run check:console-board"))
}

fn repository() -> PathBuf {
    PathBuf::from(SystemEnv.var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../../..")
}

fn console_app() -> PathBuf {
    repository().join("tsworkspace/apps/console")
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// The id Board gives a subject: the tenant is part of it, so equal ids mean an equal tenant.
fn caller(tenant: &TenantAccount, issuer: &str, subject: &str) -> String {
    let membership = TenantMembership::for_oidc_subject(
        a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
        &OidcIssuerUrl::parse(issuer).unwrap(),
        &ExternalSubject::new(subject).unwrap(),
    )
    .unwrap();
    membership.principal().id().to_string()
}

struct SpiceDb {
    _container: DockerContainer,
    endpoint: String,
    token: String,
    http: reqwest::Client,
}

impl SpiceDb {
    async fn start() -> Self {
        // Joining the lifeline's PID namespace takes the server down with a test process that is killed.
        let lifeline = format!("container:{}", process_lifeline().await);
        let started = StdCommand::new("docker")
            .args(["run", "--detach", "--rm", "--pid", &lifeline])
            .args(["--publish", "127.0.0.1::8443", SPICEDB_IMAGE])
            .args(["serve-testing", "--http-enabled"])
            .output();
        let container = DockerContainer::from_run("the SpiceDB test server", started).unwrap();
        let graph = Self {
            endpoint: format!("http://{}", container.published_address(8443).unwrap()),
            _container: container,
            token: uuid::Uuid::new_v4().to_string(),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let schema = repository().join("rsworkspace/crates/board/board-server/permissions.zed");
        let schema = json!({ "schema": std::fs::read_to_string(schema).unwrap() });
        eventually("SpiceDB took the Board schema", Duration::from_secs(30), async || {
            graph.write("schema", &schema).await
        })
        .await;
        graph
    }

    async fn write(&self, what: &str, body: &Value) -> bool {
        self.http
            .post(format!("{}/v1/{what}/write", self.endpoint))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .is_ok_and(|reply| reply.status().is_success())
    }

    async fn relate(&self, tenant: &TenantAccount, relation: &str, caller: &str) {
        let update = json!({"updates": [{
            "operation": "OPERATION_TOUCH",
            "relationship": {
                "resource": {"objectType": "board_parent", "objectId": tenant.as_str()},
                "relation": relation,
                "subject": {"object": {"objectType": "board_identity", "objectId": caller}},
            },
        }]});
        assert!(self.write("relationships", &update).await, "cannot write {relation}");
    }
}

async fn eventually(what: &str, within: Duration, check: impl AsyncFn() -> bool) {
    let settled = tokio::time::timeout(within, async {
        while !check().await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    assert!(settled.await.is_ok(), "timed out before {what}");
}

/// The published sandbox stack on this machine: broker, subprocess worker and WebSocket gateway.
struct Sandbox {
    service: Service,
    gateway: String,
    key_file: PathBuf,
    agent: PathBuf,
    _nats: JetStreamTestServer,
}

impl Sandbox {
    async fn start(work: &Path) -> Self {
        let nats = JetStreamTestServer::start().await;
        let nats_port = nats.address().rsplit(':').next().unwrap().to_owned();
        // `trogon-sandbox-dev` starts its own `nats-server`. A container owns that port here, so it gets a stand-in.
        let path = work.join("path");
        std::fs::create_dir(&path).unwrap();
        script(&path.join("nats-server"), "#!/bin/sh\nexec sleep 3600\n");
        let agent = work.join("agent");
        script(&agent, "#!/bin/sh\nexec /bin/sleep 900\n");
        let key_file = work.join("sandbox-key");
        let gateway = format!("127.0.0.1:{}", free_port().await);
        let launcher = binary("trogon-sandbox-dev");
        for name in [
            "trogon-sandbox-broker",
            "trogon-sandbox-subprocess-worker",
            "trogon-sandbox-ws-gateway",
        ] {
            assert_eq!(binary(name).parent(), launcher.parent());
        }
        let search = std::env::join_paths(
            std::iter::once(path).chain(std::env::split_paths(&SystemEnv.var_os("PATH").unwrap())),
        );
        let mut service = Service::spawn(
            "the sandbox stack",
            Command::new(&launcher)
                .args(["--worker", "subprocess", "--isolation-backend", "none"])
                .args(["--nats-port", &nats_port, "--gateway-listen", &gateway])
                .arg("--agent-binary")
                .arg(&agent)
                .arg("--api-key-file")
                .arg(&key_file)
                .arg("--bin-dir")
                .arg(launcher.parent().unwrap())
                .env("PATH", search.unwrap())
                .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
                .env("SANDBOX_EGRESS_PROXY_BINARY", binary("trogon-sandbox-egress-proxyd"))
                .stdout(Stdio::piped()),
        );
        service
            .announces("Press Ctrl-C to stop everything.", Duration::from_secs(150))
            .await;
        Self {
            service,
            gateway: format!("http://{gateway}"),
            key_file,
            agent,
            _nats: nats,
        }
    }
}

/// Stands in for the worker process of a task: it answers Board's live-run probes with the run last `PUT` to the
/// returned address, and leaves them unanswered, as a dead worker does, while that run is `null`.
async fn worker(nats: &TlsTestServer) -> String {
    let client = async_nats::ConnectOptions::new()
        .require_tls(true)
        .add_root_certificates(nats.ca())
        .add_client_certificate(nats.client_cert(), nats.client_key())
        .connect(nats.address())
        .await
        .unwrap();
    let mut probes = client.subscribe(LIVE_RUN_PROBES).await.unwrap();
    client.flush().await.unwrap();
    let held = Arc::new(Mutex::new(Value::Null));
    let answering = held.clone();
    tokio::spawn(async move {
        while let Some(probe) = probes.next().await {
            let mut reply = answering.lock().unwrap().clone();
            if reply.is_null() {
                continue;
            }
            let request: Value = serde_json::from_slice(&probe.payload).unwrap();
            for field in ["nonce", "board", "task"] {
                reply[field] = request[field].clone();
            }
            let reply = serde_json::to_vec(&reply).unwrap();
            client.publish(probe.reply.unwrap(), reply.into()).await.unwrap();
        }
    });
    let hold = put(async move |Json(run): Json<Value>| *held.lock().unwrap() = run);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, Router::new().route("/run", hold)).await });
    format!("http://{address}/run")
}

struct Certificate {
    cert: PathBuf,
    key: PathBuf,
}

/// Starts the production Console server at `origin`, on this host, in front of `relay`.
async fn console(
    name: &'static str,
    mode: &str,
    origin: &str,
    relay: Router,
    tls: &Certificate,
    stack: &Upstreams,
) -> Service {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let relay_port = listener.local_addr().unwrap().port();
    let port = Url::parse(origin).unwrap().port().unwrap();
    let options = if mode == "direct-oidc" {
        vec![
            ("TROGONAI_CONSOLE_LISTEN_PORT", port.to_string()),
            ("TROGONAI_CONSOLE_API_TOKENS", "true".to_owned()),
        ]
    } else {
        let key = stack.sandbox_key.to_str().unwrap().to_owned();
        vec![("TROGONAI_SANDBOX_API_KEY_FILE", key)]
    };
    tokio::spawn(async move { axum::serve(listener, relay).await });
    let service = Service::spawn(
        name,
        Command::new("node")
            .current_dir(console_app())
            .arg("src/server/start-provider-console.ts")
            .args(["--dashboard-config", "src/server/testing/board-only.toml"])
            .env("VITE_PROVIDER_CONSOLE_ORIGIN", origin)
            .env("TROGONAI_PROVIDER_RELAY_PORT", relay_port.to_string())
            .env("TROGONAI_CONSOLE_AUTH_MODE", mode)
            .env("TROGONAI_PROVIDER_TLS_CERT_FILE", &tls.cert)
            .env("TROGONAI_PROVIDER_TLS_KEY_FILE", &tls.key)
            .env("TROGONAI_BOARD_UPSTREAM_URL", &stack.board)
            .env("TROGONAI_BOARD_TERMINAL_UPSTREAM_URL", &stack.terminal)
            .envs(options)
            .stdout(Stdio::null()),
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(&tls.cert).unwrap()).unwrap())
        .redirect(reqwest::redirect::Policy::none())
        .resolve(HOSTED, (Ipv4Addr::LOCALHOST, port).into())
        .build()
        .unwrap();
    eventually(name, Duration::from_secs(60), async || {
        http.get(format!("{origin}/boards"))
            .send()
            .await
            .is_ok_and(|reply| reply.status() == StatusCode::OK)
    })
    .await;
    service
}

struct Upstreams {
    board: String,
    terminal: String,
    sandbox_key: PathBuf,
}

async fn suite(stack: &Value, authority: &Path) -> ExitStatus {
    Command::new("node")
        .current_dir(console_app())
        .args(["node_modules/vitest/vitest.mjs", "run"])
        .args(["--config", "src/features/board/acceptance/vitest.config.ts"])
        .env("TROGONAI_BOARD_ACCEPTANCE_STACK", stack.to_string())
        .env("NODE_EXTRA_CA_CERTS", authority)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the built Console, Node, Docker, the Board server and the sandbox binaries"]
async fn board_gateways_and_terminal_agree_with_real_services() {
    tokio::time::timeout(Duration::from_secs(600), Box::pin(acceptance()))
        .await
        .unwrap();
}

async fn acceptance() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let (board_port, direct_port, proxy_port) = (free_port().await, free_port().await, free_port().await);
    let hosted = format!("https://{HOSTED}:{}", free_port().await);
    let board = format!("http://127.0.0.1:{board_port}");
    let direct = format!("https://localhost:{direct_port}");
    let proxied = format!("https://localhost:{proxy_port}");
    let ingress_callback = format!("{proxied}/oauth2/callback");
    // One certificate for every name. Two from rcgen would share a subject, and Node then trusts only one.
    let loopback = vec![
        "localhost".to_owned(),
        Ipv4Addr::LOCALHOST.to_string(),
        HOSTED.to_owned(),
    ];
    let certificate = rcgen::generate_simple_self_signed(loopback).unwrap();
    let ca = certificate.cert.pem();
    let issuer = BoardIssuer::start(
        &certificate,
        // The Console and the ingress in front of it are one public client, whose tokens Board also accepts.
        Registration {
            id: CLIENT,
            redirects: vec![
                format!("{direct}/auth/callback"),
                format!("{hosted}/auth/callback"),
                ingress_callback.clone(),
            ],
        },
    )
    .await;

    let (tenant, elsewhere) = (tenant(), tenant());
    let principal = |subject| caller(&tenant, &issuer.issuer, subject);
    let graph = SpiceDb::start().await;
    for relation in ["person", "administrator"] {
        graph.relate(&tenant, relation, &principal(OWNER)).await;
        let foreign = caller(&elsewhere, &issuer.issuer, VISITOR);
        graph.relate(&tenant, relation, &foreign).await;
    }
    for relation in ["person", "contributor"] {
        graph.relate(&tenant, relation, &principal(MEMBER)).await;
    }

    let tls = Certificate {
        cert: work.join("loopback.pem"),
        key: work.join("loopback.key"),
    };
    std::fs::write(&tls.cert, &ca).unwrap();
    std::fs::write(&tls.key, certificate.signing_key.serialize_pem()).unwrap();
    let nats = TlsTestServer::start_jetstream_verifying_clients().await;
    let board_server = Service::spawn(
        "the Board server",
        Command::new(binary("board-server"))
            .env("BOARD_LISTEN", format!("127.0.0.1:{board_port}"))
            .env("BOARD_TENANT", tenant.as_str())
            .env("BOARD_OIDC_ISSUER", &issuer.issuer)
            .env("BOARD_OIDC_CA_FILE", &tls.cert)
            .env("BOARD_OIDC_AUDIENCE", BOARD_AUDIENCE)
            .env("BOARD_OIDC_ACCEPTED_AUDIENCES", CLIENT)
            .env("BOARD_SPICEDB_ENDPOINT", &graph.endpoint)
            .env("BOARD_SPICEDB_TOKEN", &graph.token)
            .env("BOARD_LIVE_RUN_DETAILS", "true")
            .env("BOARD_SUPERVISION_WRITES", "true")
            .env("BOARD_NATS_URL", nats.address())
            .env("BOARD_NATS_CA", nats.ca())
            .env("BOARD_NATS_CERT", nats.client_cert())
            .env("BOARD_NATS_KEY", nats.client_key()),
    );
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    eventually("Board was ready", Duration::from_secs(90), async || {
        let readiness = http.get(format!("{board}/-/readiness")).send().await;
        readiness.is_ok_and(|reply| reply.status().is_success())
    })
    .await;

    let sandbox = Sandbox::start(work).await;
    let upstreams = Upstreams {
        board,
        terminal: sandbox.gateway.clone(),
        sandbox_key: sandbox.key_file.clone(),
    };
    // Only Provider settings reads this bus, and these Consoles serve Board alone.
    let relay = || Relay {
        tenant: tenant.clone(),
        nats: NatsConfig::from_url("nats://localhost:4222"),
    };
    let session_relay = async |origin: &str, tokens| {
        let sessions =
            ConsoleIdentity::discover_for_tenant(&issuer.issuer, CLIENT, origin, &tenant, Some(ca.as_bytes()))
                .await
                .unwrap();
        let console = Console {
            origin: public_origin(origin).unwrap(),
            sessions,
            oauth: None,
        };
        router(console, tokens, relay())
    };
    let direct_relay = session_relay(&direct, None).await;
    let tokens = api_tokens(&issuer.issuer, issuer.jwks.clone(), &tenant, &hosted, BOARD_AUDIENCE);
    let hosted_relay = session_relay(&hosted, Some(tokens)).await;
    let config = DashboardAuthentication::trusted_proxy("console", "proxy", &issuer.issuer, CLIENT, &proxied).unwrap();
    let verifier = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(&issuer.issuer).unwrap(),
        vec![CLIENT.to_owned()],
        serde_json::from_value(issuer.jwks.clone()).unwrap(),
    );
    let proxy = TrustedProxy::with_verifier(&config, tenant.as_str(), Arc::new(verifier)).unwrap();
    let proxy_relay = proxy_router(
        public_origin(&proxied).unwrap(),
        config.public_view(),
        Authenticator::External(proxy),
        None,
        relay(),
    );
    let consoles = [
        console("the Console", "oidc", &direct, direct_relay, &tls, &upstreams).await,
        console(
            "the Console that takes API tokens",
            "direct-oidc",
            &hosted,
            hosted_relay,
            &tls,
            &upstreams,
        )
        .await,
        console(
            "the Console behind an ingress",
            "trusted-proxy",
            &proxied,
            proxy_relay,
            &tls,
            &upstreams,
        )
        .await,
    ];

    let person = |subject| json!({ "subject": subject, "principal": principal(subject) });
    let sandbox_key = std::fs::read_to_string(&sandbox.key_file).unwrap();
    let stack = json!({
        "issuer": issuer.issuer,
        "console": direct,
        "hosted": hosted,
        "proxied": proxied,
        "ingress": { "client": CLIENT, "callback": ingress_callback },
        "apiTokens": {
            "member": issuer.access_token(BOARD_AUDIENCE, MEMBER),
            "misaddressed": issuer.access_token("another-api", MEMBER),
        },
        "people": { "owner": person(OWNER), "member": person(MEMBER), "visitor": person(VISITOR) },
        "sandbox": { "gateway": sandbox.gateway, "key": sandbox_key.trim(), "agent": sandbox.agent },
        "worker": worker(&nats).await,
    });
    let outcome = suite(&stack, &tls.cert).await;

    for service in consoles {
        service.stop().await;
    }
    sandbox.service.stop().await;
    board_server.stop().await;
    assert!(outcome.success(), "the Board acceptance suite failed");
}
