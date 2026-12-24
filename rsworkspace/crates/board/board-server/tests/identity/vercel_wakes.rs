use anyhow::{Context, Result, bail, ensure};
use board_client::trogonai::board::v1alpha1 as api;
use board_domain::board::{Principal, vercel_projects_group};
use board_runtime::Store;
use board_server::{
    Gateway, VercelBindings, VercelProjectBinding, VercelWakeDelivery, VercelWakeTarget, auth::TenantAuthority,
};
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;
use trogon_std::env::{ReadEnv, SystemEnv};
use ulid::Ulid;

use super::{ACCOUNT, AUDIENCE, AudienceAccount, BearerToken, OidcVerifier, SpiceDb, common, signed_identities};

const TEAM: &str = "team_watchfixture";
const PROJECT: &str = "prj_watchfixture";
const ENVIRONMENT: &str = "preview";
const CHANNEL: &str = "ci/wakes/check";
const PATH: &str = "/api/board";
const BRANCH: &str = "feature/checks";

#[derive(Debug, PartialEq, Eq)]
struct Wake {
    team: String,
    project: String,
    environment: String,
    path: String,
    branch: Option<String>,
    hash: String,
    queued_threads: Vec<String>,
}

struct TestDelivery {
    store: Store,
    board: String,
    owner: Principal,
    calls: Mutex<Vec<Wake>>,
    enabled: AtomicBool,
}

#[async_trait::async_trait]
impl VercelWakeDelivery for TestDelivery {
    fn supports(&self, _target: &VercelWakeTarget) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    async fn wake(&self, target: &VercelWakeTarget, hash: &str) -> Result<()> {
        let queue = self.store.pull_watchers().await?;
        let snapshot = queue.snapshot(&self.board, &self.owner).await?;
        let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
        let queued_threads = snapshot
            .claimable(now)
            .into_iter()
            .map(|item| item.source.thread)
            .collect();
        let mut calls = self.calls.lock().await;
        calls.push(Wake {
            team: target.team_id.clone(),
            project: target.project_id.clone(),
            environment: target.environment.clone(),
            path: target.path.clone(),
            branch: target.branch.clone(),
            hash: hash.to_owned(),
            queued_threads,
        });
        if calls.len() == 1 {
            bail!("disposable wake transport failed");
        }
        Ok(())
    }
}

async fn response(request: RequestBuilder, expected: StatusCode) -> Result<Value> {
    let response = request.send().await?;
    let status = response.status();
    let body: Value = response.json().await?;
    ensure!(status == expected, "expected {expected}, received {status}: {body}");
    Ok(body)
}

async fn stock_sdk(package: &Path, mount: &str, token: &str, action: &str, args: &[&str]) -> Result<Value> {
    let mut command = tokio::process::Command::new("node");
    command
        .args(["--input-type=module", "--eval", include_str!("vercel_wakes.mjs")])
        .arg(package)
        .arg(action)
        .args(args)
        .env("BOARD_URL", mount)
        .env("BOARD_TOKEN", token)
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .context("published Board SDK did not respond")??;
    ensure!(
        output.status.success(),
        "published Board SDK wake workflow failed at {action} ({})",
        output.status,
    );
    serde_json::from_slice(&output.stdout).context("published Board SDK wake workflow result")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vercel_preview_watchers_wake_with_durable_matches_and_current_project_access() -> Result<()> {
    let graph = SpiceDb::start().await?;
    let broker = common::Server::start().await;
    let (verifier, tokens) = signed_identities(&["wake-manager", "wake-preview-workload"])?;
    let [manager_token, project_token] = tokens.as_slice() else {
        bail!("expected two fixture credentials");
    };
    for (token, kind, role) in [
        (manager_token, "person", "administrator"),
        (project_token, "workload", "contributor"),
    ] {
        let verified = verifier
            .verify(&BearerToken::new(token), &AudienceAccount::new(ACCOUNT))
            .await?;
        graph
            .membership(
                verified.claims().caller_id.as_str(),
                &[("OPERATION_TOUCH", kind), ("OPERATION_TOUCH", role)],
            )
            .await?;
    }
    let verified = verifier
        .verify(&BearerToken::new(project_token), &AudienceAccount::new(ACCOUNT))
        .await?;
    let project_workload = verified.claims().caller_id.as_str().to_owned();
    let group = vercel_projects_group(TEAM, ENVIRONMENT);
    graph
        .group_membership(&group, &project_workload, "OPERATION_TOUCH")
        .await?;

    let store = Store::open(broker.jetstream().await).await?.with_parent(ACCOUNT);
    let auth = Arc::new(TenantAuthority::with_verifier(
        verifier,
        ACCOUNT,
        &graph.endpoint,
        graph.token.clone(),
    )?);
    let gateway = Gateway {
        store: store.clone(),
        auth,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let delivery = Arc::new(TestDelivery {
        store,
        board: board.clone(),
        owner: Principal::Workload(project_workload.clone().try_into()?),
        calls: Mutex::default(),
        enabled: AtomicBool::new(false),
    });
    let bindings = || VercelBindings {
        projects: vec![VercelProjectBinding {
            project_id: PROJECT.into(),
            name: None,
            environment: ENVIRONMENT.into(),
            workload_id: project_workload.clone(),
        }],
        ..Default::default()
    };
    let (router, worker) =
        gateway.router_with_vercel_wakes(&board, mount.parse()?, AUDIENCE, TEAM, bindings(), delivery.clone())?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let sdk = board_client::connect(&endpoint, connectrpc::Protocol::Connect, Some(manager_token), None)?;
    sdk.mutate_board(api::MutateBoardRequest {
        board_id: board.clone(),
        action: Some(api::mutate_board_request::Action::CreateName(
            "Watcher wake fixture".into(),
        )),
        ..Default::default()
    })
    .await
    .context("creating the native watcher fixture board")?;

    let http = &graph.client;
    let discovery = response(http.get(&mount), StatusCode::OK).await?;
    assert_eq!(discovery["wake_by_path"], true);
    response(
        http.post(format!("{mount}/grants"))
            .bearer_auth(manager_token)
            .json(&json!({
                "principals":[{"kind":"project","project":PROJECT,"environments":[ENVIRONMENT]}],
                "can":{(CHANNEL):["read","post"]}
            })),
        StatusCode::CREATED,
    )
    .await?;
    let register = |token: &str| {
        http.post(format!("{mount}/watchers"))
            .bearer_auth(token)
            .json(&json!({"path":PATH,"branch":BRANCH,"watch":{"checks":{"tail":CHANNEL}}}))
    };
    let denied = response(register(manager_token), StatusCode::FORBIDDEN).await?;
    assert_eq!(denied["error"]["code"], "not_a_project");
    let unavailable = response(register(project_token), StatusCode::NOT_IMPLEMENTED).await?;
    assert_eq!(unavailable["error"]["code"], "no_wake_by_path");
    delivery.enabled.store(true, Ordering::Relaxed);
    let stock = SystemEnv
        .var_os("BOARD_TEST_VERCEL_PACKAGE")
        .map(|package| PathBuf::from(package).canonicalize())
        .transpose()?;
    let saved = if let Some(package) = &stock {
        stock_sdk(package, &mount, project_token, "register", &[PATH, BRANCH, CHANNEL]).await?
    } else {
        response(register(project_token), StatusCode::OK).await?
    };
    assert_eq!(saved["owner"], "vercel:project:prj_watchfixture:preview");
    assert_eq!(saved["path"], PATH);
    assert_eq!(saved["branch"], BRANCH);
    assert!(saved["url"].is_null());
    let hash = saved["hash"].as_str().context("registration hash")?;
    let listed = response(
        http.get(format!("{mount}/watchers")).bearer_auth(project_token),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(listed["watchers"], json!([saved]));

    let post = |text: &str| {
        http.post(format!("{mount}/messages"))
            .bearer_auth(manager_token)
            .json(&json!({"channel":CHANNEL,"text":text}))
    };
    let posted = response(post("Wake the preview"), StatusCode::CREATED)
        .await
        .context("posting the first wake source")?;
    let message = posted["message"]["id"].as_str().context("posted message ID")?;
    let expected = Wake {
        team: TEAM.into(),
        project: PROJECT.into(),
        environment: ENVIRONMENT.into(),
        path: PATH.into(),
        branch: Some(BRANCH.into()),
        hash: hash.into(),
        queued_threads: vec![message.into()],
    };
    let _ = worker.tick().await;
    assert_eq!(delivery.calls.lock().await.iter().collect::<Vec<_>>(), [&expected]);

    let reopened = Gateway {
        store: Store::open(broker.jetstream().await).await?.with_parent(ACCOUNT),
        auth: gateway.auth.clone(),
    };
    let (_, worker) =
        reopened.router_with_vercel_wakes(&board, mount.parse()?, AUDIENCE, TEAM, bindings(), delivery.clone())?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let _ = worker.tick().await;
            if delivery.calls.lock().await.len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("transport failure did not retry after reopening the gateway")?;
    assert_eq!(
        delivery.calls.lock().await.iter().collect::<Vec<_>>(),
        [&expected, &expected]
    );

    if let Some(package) = &stock {
        stock_sdk(package, &mount, project_token, "ack", &[message]).await?;
    } else {
        let matches_url = format!("{mount}/watchers/matches");
        let pull = || http.get(&matches_url).bearer_auth(project_token);
        let matches = response(pull(), StatusCode::OK).await?;
        let entries = matches["matches"].as_array().context("watcher matches")?;
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry["event"]["message"]["id"], message);
        let match_id = entry["id"].as_str().context("watcher match ID")?;
        response(
            http.post(format!("{matches_url}/{match_id}/ack"))
                .bearer_auth(project_token)
                .json(&json!({"lease":entry["lease"]})),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(response(pull(), StatusCode::OK).await?["matches"], json!([]));
    }

    let profile = "Wake-Bot";
    let projected = response(
        http.get(format!("{mount}/me"))
            .bearer_auth(project_token)
            .header("x-board-profile", profile),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(projected["actor"], "vercel:project:prj_watchfixture:preview+wake-bot");
    let own = response(
        http.post(format!("{mount}/messages"))
            .bearer_auth(project_token)
            .header("x-board-profile", profile)
            .json(&json!({"channel":CHANNEL,"text":"Write from the watcher profile"})),
        StatusCode::CREATED,
    )
    .await?;
    let matches_url = format!("{mount}/watchers/matches");
    let matches = response(http.get(&matches_url).bearer_auth(project_token), StatusCode::OK).await?;
    let entries = matches["matches"].as_array().context("matches from the project")?;
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    let event = &entry["event"];
    assert_eq!(event["message"]["id"], own["message"]["id"]);
    assert_eq!(event["actor"]["id"], projected["actor"]);
    assert_eq!(event["payload"]["by"]["actor"], projected["actor"]);
    assert_eq!(event["message"]["by"]["actor"], projected["actor"]);
    let match_id = entry["id"].as_str().context("project's match id")?;
    response(
        http.post(format!("{matches_url}/{match_id}/ack"))
            .bearer_auth(project_token)
            .json(&json!({"lease":entry["lease"]})),
        StatusCode::OK,
    )
    .await?;

    graph
        .group_membership(&group, &project_workload, "OPERATION_DELETE")
        .await?;
    response(post("No wake after revocation"), StatusCode::CREATED)
        .await
        .context("posting a wake source after revoking project membership")?;
    tokio::time::sleep(Duration::from_secs(6)).await;
    worker.tick().await?;
    assert_eq!(delivery.calls.lock().await.len(), 2);
    server.abort();
    Ok(())
}
