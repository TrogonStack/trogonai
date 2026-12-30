//! Direct Console sign-in, durable Team membership and Project access withdrawal.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "the parent is included by path in the local stack suite"
    )
)]
#[path = "teams_tests/inventory.rs"]
mod inventory;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "the parent is included by path in the local stack suite"
    )
)]
#[path = "teams_tests/membership.rs"]
mod membership;

use super::board_issuer::{BoardIssuer, Registration};
use super::board_tests::{binary, caller, console_app};
use super::*;
use axum::routing::post;
use rand_core::{OsRng, RngCore};
use std::path::Path;
use tokio::sync::{mpsc, oneshot};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "mise run check:console-teams builds the Console and Team host and requires Docker and mkcert"]
async fn signed_console_team_membership_survives_host_replacement() {
    tokio::time::timeout(Duration::from_secs(180), Box::pin(acceptance(Frontend::Jsdom)))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "mise run check:console-teams --browser requires Docker, mkcert and Chrome or Chromium"]
async fn signed_console_team_browser_survives_host_replacement() {
    tokio::time::timeout(Duration::from_secs(180), Box::pin(acceptance(Frontend::Browser)))
        .await
        .unwrap();
}

enum Frontend {
    Jsdom,
    Browser,
}

async fn acceptance(frontend: Frontend) {
    let port = free_port().await;
    let origin = format!("https://localhost:{port}");
    let certificate = rcgen::generate_simple_self_signed(vec![Ipv4Addr::LOCALHOST.to_string()]).unwrap();
    let ca = certificate.cert.pem();
    let issuer = BoardIssuer::start(
        &certificate,
        Registration {
            id: CLIENT,
            redirects: vec![format!("{origin}/auth/callback")],
        },
    )
    .await;
    let tenant = tenant();
    let person = caller(&tenant, &issuer.issuer, "owner.example");
    let member = caller(&tenant, &issuer.issuer, "member.example");
    let administrator = caller(&tenant, &issuer.issuer, "administrator.example");
    let broker = TlsTestServer::start_jetstream_verifying_clients().await;
    let client = broker
        .connect_options(trogon_nats::NatsAuth::None)
        .await
        .unwrap()
        .add_client_certificate(broker.client_cert(), broker.client_key())
        .connect(broker.address())
        .await
        .unwrap();
    let js = async_nats::jetstream::new(client.clone());
    let mut shop = inventory::provision(&js, tenant.as_str()).await;
    let roles = membership::Membership::start(client, administrator, &person, &member).await;
    let mut vault = zeroize::Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *vault);
    let mut host = Command::new(binary("trogon-team-rpc"));
    host.env_clear()
        .env("TROGONAI_PEER_VAULT_KEY_HEX", hex::encode(*vault))
        .arg("--managed-peers")
        .env("NATS_URL", broker.address())
        .env("NATS_CA", broker.ca())
        .env("NATS_CERT", broker.client_cert())
        .env("NATS_KEY", broker.client_key())
        .env("TROGONAI_TEAM_OIDC_CA_PEM", &ca)
        .args(["--issuer", &issuer.issuer, "--origin", &origin, "--audience", CLIENT])
        .args([
            "--tenant",
            tenant.as_str(),
            "--project",
            "shop",
            "--manage-team-membership",
        ])
        .args([
            "--agent-stream",
            "REGISTRY",
            "--agent-prefix",
            "fixture.registry",
            "--agent-minimum-replicas",
            "1",
            "--max-bytes",
            "67108864",
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true);

    let sessions = ConsoleIdentity::discover_for_tenant(&issuer.issuer, CLIENT, &origin, &tenant, Some(ca.as_bytes()))
        .await
        .unwrap();
    let relay = router(
        Console {
            origin: public_origin(&origin).unwrap(),
            sessions,
            oauth: None,
        },
        Relay {
            tenant,
            nats: NatsConfig::from_url(broker.address()),
        },
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let relay_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, relay).await.unwrap() });

    let address = format!("127.0.0.1:{}", free_port().await);
    host.args(["--listen", &address]);
    let mut team = start_host(&mut host, &address).await;
    let mut console = start_console(relay_port, port, &address).await;
    let (control, mut actions) = controls().await;
    let stack = json!({"console": origin, "issuer": issuer.issuer, "control": control});
    let directory = tempfile::tempdir().unwrap();
    let roots = directory.path().join("roots.pem");
    trust_loopback(&roots, &ca).await;
    let mut tests = Command::new("node");
    tests.current_dir(console_app());
    match frontend {
        Frontend::Jsdom => {
            tests.args([
                "node_modules/vitest/vitest.mjs",
                "run",
                "--config",
                "src/features/teams/acceptance/vitest.config.ts",
            ]);
        }
        Frontend::Browser => {
            tests
                .env_remove("DEBUG")
                .env_remove("PWDEBUG")
                .arg("src/features/teams/acceptance/browser-runner.ts");
        }
    }
    let mut tests = tests
        .env("TROGONAI_TEAMS_ACCEPTANCE_STACK", stack.to_string())
        .env("NODE_EXTRA_CA_CERTS", roots)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut expected = [Action::Replace, Action::Revoke, Action::Archive, Action::Reopen].into_iter();
    loop {
        tokio::select! {
            status = tests.wait() => {
                assert!(status.unwrap().success(), "Console Teams acceptance failed");
                break;
            }
            action = actions.recv() => {
                let (action, done) = action.unwrap();
                assert_eq!(expected.next(), Some(action));
                match action {
                    Action::Replace => {
                        team.kill().await.unwrap();
                        team = start_host(&mut host, &address).await;
                    }
                    Action::Revoke => roles.revoke().await,
                    Action::Archive => shop.archive(&js).await,
                    Action::Reopen => shop.reopen(&js).await,
                }
                done.send(()).unwrap();
            }
        }
    }
    assert_eq!(expected.next(), None);
    team.kill().await.unwrap();
    console.kill().await.unwrap();
    roles.stop().await;
}

async fn start_host(command: &mut Command, address: &str) -> Child {
    let mut child = command.spawn().unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            assert!(child.try_wait().unwrap().is_none(), "Team host exited at startup");
            if client
                .get(format!("http://{address}/-/liveness"))
                .send()
                .await
                .is_ok_and(|r| r.status() == StatusCode::OK)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    child
}

async fn start_console(relay: u16, port: u16, address: &str) -> Child {
    let mut child = Command::new("node")
        .current_dir(console_app())
        .arg("src/server/start-provider-integration.ts")
        .args([relay.to_string(), port.to_string()])
        .args(["--dashboard-config", "src/server/testing/teams-only.toml"])
        .env("TROGONAI_TEAMS_UPSTREAM_URL", format!("http://{address}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let announcement = lines.next_line().await.unwrap().expect("Console did not start");
    let ready: Value = serde_json::from_str(&announcement).unwrap();
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["origin"], format!("https://localhost:{port}"));
    child
}

async fn trust_loopback(path: &Path, issuer: &str) {
    let root = Command::new("mkcert").arg("-CAROOT").output().await.unwrap();
    assert!(root.status.success());
    let directory = String::from_utf8(root.stdout).unwrap();
    let console = tokio::fs::read_to_string(Path::new(directory.trim()).join("rootCA.pem"))
        .await
        .unwrap();
    tokio::fs::write(path, format!("{console}\n{issuer}")).await.unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Replace,
    Revoke,
    Archive,
    Reopen,
}

type RequestAction = (Action, oneshot::Sender<()>);

// Only the test client receives this loopback control URL.
async fn controls() -> (String, mpsc::Receiver<RequestAction>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let (send, receive) = mpsc::channel(1);
    let path = format!("/{}", uuid::Uuid::new_v4());
    let endpoint = format!("http://{}{path}", listener.local_addr().unwrap());
    let mut app = Router::new();
    for (name, action) in [
        ("replace", Action::Replace),
        ("revoke", Action::Revoke),
        ("archive", Action::Archive),
        ("reopen", Action::Reopen),
    ] {
        let sender = send.clone();
        app = app.route(
            &format!("{path}/{name}"),
            post(move || async move {
                let (done, wait) = oneshot::channel();
                sender.send((action, done)).await.unwrap();
                wait.await.unwrap();
                StatusCode::NO_CONTENT
            }),
        );
    }
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, receive)
}
