use super::{
    Authority, Caller, ConnectError, Gateway, Permission, Principal, Protocol, Store, TestAuthority, api, common,
    vercel_profiles::ProfileAuthority,
};
use anyhow::{Context, ensure};
use board_domain::watcher::Owner;
use std::collections::BTreeSet;
use std::{path::PathBuf, sync::Arc};
use ulid::Ulid;

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board package"]
async fn stock_vercel_cli_reports_protocol_conformance() -> anyhow::Result<()> {
    run_conformance(ConformanceClient::Cli).await
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board 0.57.0 package"]
async fn stock_vercel_sdk_checks_a_configured_project() -> anyhow::Result<()> {
    run_conformance(ConformanceClient::Sdk).await
}

#[derive(Clone, Copy, Debug)]
enum ConformanceClient {
    Cli,
    Sdk,
}

const OWNER_ID: &str = "local:user:owner";
const APP_ID: &str = "app_conformance";
const APP_SLUG: &str = "conformance-app";
const APP_WORKLOAD: &str = "conformance-app-workload";
const TEAM_ID: &str = "team_conformance";
const VIEWER_ID: &str = "observer";
const REPOSITORY: &str = "acme/conformance";
const REPOSITORY_ID: &str = "github:repo:acme/conformance";

struct ConformanceAuthority(ProfileAuthority, ConformanceClient);

impl ConformanceAuthority {
    fn project_membership(mut caller: Caller) -> Caller {
        if let Principal::Workload(id) = &caller.access.principal {
            let id: String = id.clone().into();
            if let Some((_, environment)) = board_domain::board::project_workload(&id) {
                caller
                    .access
                    .groups
                    .insert(board_domain::board::vercel_projects_group(TEAM_ID, environment));
            }
        }
        caller
    }

    fn app_credential(&self) -> String {
        format!("{}.app", self.0.0.observer)
    }

    fn repository_credential(&self) -> String {
        format!("{}.repository", self.0.0.observer)
    }
}

fn stock_cli_selector(id: &str) -> bool {
    fn uuid_prefix(suffix: &str) -> bool {
        suffix.len() == 8
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    // @vercel/board 0.57.0 derives both stock defaults from the first eight UUID characters.
    board_domain::board::project_workload(id).is_some_and(|(project, environment)| {
        matches!(environment, "preview" | "production")
            && project.strip_prefix("prj_conformance").is_some_and(uuid_prefix)
    }) || id
        .strip_prefix("github:repo:acme/conformance-")
        .is_some_and(uuid_prefix)
}

#[async_trait::async_trait]
impl Authority for ConformanceAuthority {
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        let mut ids = self.0.assignment_ids().await?;
        ids.remove("owner");
        ids.insert(OWNER_ID.into());
        ids.insert(REPOSITORY_ID.into());
        Ok(ids)
    }

    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        match id {
            OWNER_ID => self.caller(store, board, &self.0.0.owner, None).await.map(Some),
            REPOSITORY_ID => self
                .caller(store, board, &self.repository_credential(), None)
                .await
                .map(Some),
            APP_WORKLOAD => self.caller(store, board, &self.app_credential(), None).await.map(Some),
            VIEWER_ID => self.caller(store, board, &self.0.0.observer, None).await.map(Some),
            "owner" => Ok(None),
            id if matches!(self.1, ConformanceClient::Cli) && stock_cli_selector(id) => {
                let mut caller = self.0.caller(store, board, &self.0.0.observer, None).await?;
                caller.access.principal = Principal::Workload(id.to_owned().try_into().unwrap());
                Ok(Some(Self::project_membership(caller)))
            }
            _ => Ok(self
                .0
                .assignment_identity(store, board, id)
                .await?
                .map(Self::project_membership)),
        }
    }

    async fn caller(
        &self,
        store: &Store,
        board: &str,
        token: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        let is_repository = token == self.repository_credential();
        let is_app = token == self.app_credential();
        let credential = if is_repository || is_app {
            &self.0.0.observer
        } else {
            token
        };
        let mut caller = self.0.caller(store, board, credential, profile).await?;
        if is_repository {
            caller.access.principal = Principal::Workload(REPOSITORY_ID.to_owned().try_into().unwrap());
        } else if is_app {
            caller.access.principal = Principal::Workload(APP_WORKLOAD.to_owned().try_into().unwrap());
            caller.access.groups.insert(format!("vercel:apps:{TEAM_ID}"));
        } else if token == self.0.0.owner {
            caller.access.principal = Principal::Person(OWNER_ID.to_owned().try_into().unwrap());
        } else if token == self.0.0.observer {
            caller.access.role_cap = BTreeSet::from([Permission::Read, Permission::React]);
        }
        if token == self.0.0.machine_credential() {
            caller
                .access
                .groups
                .insert(board_domain::board::vercel_projects_group("team_another", "production"));
        }
        Ok(Self::project_membership(caller))
    }

    async fn recall(&self, store: &Store, board: &str, owner: &Owner) -> anyhow::Result<Option<Caller>> {
        let mut fixture_owner = owner.clone();
        if fixture_owner.principal != Principal::Person(OWNER_ID.to_owned().try_into()?) {
            return Ok(None);
        }
        fixture_owner.principal = Principal::Person("owner".to_owned().try_into()?);
        let recalled = self.0.recall(store, board, &fixture_owner).await?;
        Ok(recalled.map(|mut caller| {
            caller.access.principal = owner.principal.clone();
            caller
        }))
    }
}

struct ConformanceFixture {
    _broker: common::Server,
    server: tokio::task::AbortHandle,
    store: Store,
    board: String,
    mount: String,
    owner: String,
    repository_credential: String,
    app_credential: String,
    production_credential: String,
    other_team_credential: String,
    preview_credential: String,
}

impl Drop for ConformanceFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn start_board() -> anyhow::Result<ConformanceFixture> {
    start_board_for(ConformanceClient::Sdk).await
}

async fn start_board_for(client: ConformanceClient) -> anyhow::Result<ConformanceFixture> {
    let broker = common::Server::start().await;
    let auth = Arc::new(ConformanceAuthority(
        ProfileAuthority(TestAuthority {
            owner: Ulid::new().to_string(),
            observer: Ulid::new().to_string(),
        }),
        client,
    ));
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let mount = format!("{endpoint}/compat/vercel");
    let board = format!("brd-{}", Ulid::new().to_string().to_ascii_lowercase());
    let router = gateway.router_with_vercel_apps(
        &board,
        mount.parse()?,
        "test-audience",
        Some(TEAM_ID),
        vec![board_server::VercelAppBinding {
            client_id: APP_ID.into(),
            slug: Some(APP_SLUG.into()),
            workload_id: APP_WORKLOAD.into(),
        }],
    )?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let native = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.0.0.owner), None)?;
    native
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName(
                "Vercel conformance fixture".into(),
            )),
            ..Default::default()
        })
        .await?;

    Ok(ConformanceFixture {
        _broker: broker,
        server: server.abort_handle(),
        store: gateway.store,
        board,
        mount,
        owner: auth.0.0.owner.clone(),
        repository_credential: auth.repository_credential(),
        app_credential: auth.app_credential(),
        production_credential: auth.0.0.project_credential("production"),
        other_team_credential: auth.0.0.machine_credential(),
        preview_credential: auth.0.0.project_credential("preview"),
    })
}

#[tokio::test]
async fn stock_cli_fixture_grants_its_generated_project_and_repository() -> anyhow::Result<()> {
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    let fixture = start_board_for(ConformanceClient::Cli).await?;
    let http = reqwest::Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let create = |principal| {
        http.post(&grants)
            .bearer_auth(&fixture.owner)
            .json(&json!({"principals":[principal],"can":{"fixture/":["read"]}}))
    };
    let project = |id| json!({"kind":"project","project":id,"environments":["preview","production"]});
    let repository = |name| json!({"kind":"github","repository":name});
    for principal in [
        project("prj_conformance0123abcd"),
        repository("acme/conformance-0123abcd"),
    ] {
        let response = create(principal).send().await?;
        let status = response.status();
        assert_eq!(status, StatusCode::CREATED, "{}", response.json::<Value>().await?);
    }
    for principal in [
        project("prj_conformance0123abcd0"),
        project("prj_conformance0123abcz"),
        repository("other/conformance-0123abcd"),
        repository("acme/conformance-0123abc"),
    ] {
        assert_eq!(create(principal).send().await?.status(), StatusCode::BAD_REQUEST);
    }

    let configured = start_board().await?;
    let response = http
        .post(format!("{}/grants", configured.mount))
        .bearer_auth(&configured.owner)
        .json(&json!({"principals":[project("prj_conformance0123abcd")],"can":{"fixture/":["read"]}}))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn vercel_grants_accept_the_authenticated_persons_wire_user_id() -> anyhow::Result<()> {
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    let fixture = start_board().await?;
    let http = reqwest::Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let owner = &fixture.owner;
    let response = http
        .post(format!("{grants}/batch"))
        .bearer_auth(owner)
        .json(&json!({"grants":[
            {"principals":[{"kind":"everyone"}],"can":{"locked/":[]}},
            {"principals":[{"kind":"user","userId":"owner"}],"can":{"locked/":"all"}},
        ]}))
        .send()
        .await?;
    let status = response.status();
    let response: Value = response.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    assert_eq!(response["grants"][1]["principals"][0]["userId"], "owner");

    let explanation: Value = http
        .get(format!("{grants}/explain"))
        .query(&[("channel", "locked/thread"), ("user", "owner")])
        .bearer_auth(owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(explanation["level"], "principal");
    assert_eq!(explanation["can"], json!(["read", "post", "react", "label", "manage"]));

    let id = response["grants"][1]["id"].as_str().unwrap();
    let removal = http
        .post(format!("{grants}/{id}/update"))
        .bearer_auth(owner)
        .json(&json!({"remove":[{"kind":"user","userId":"owner"}]}))
        .send()
        .await?;
    assert_eq!(removal.status(), StatusCode::BAD_REQUEST);
    assert_eq!(removal.json::<Value>().await?["error"]["code"], "grant_empty");
    Ok(())
}

#[tokio::test]
async fn vercel_canonical_person_has_a_mentionable_handle() -> anyhow::Result<()> {
    use serde_json::{Value, json};

    let fixture = start_board().await?;
    let http = reqwest::Client::new();
    let caller: Value = http
        .get(format!("{}/me", fixture.mount))
        .bearer_auth(&fixture.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(caller["principal"], OWNER_ID);
    assert_eq!(caller["handle"], "owner");

    let post = |text| {
        http.post(format!("{}/messages", fixture.mount))
            .bearer_auth(&fixture.owner)
            .json(&json!({"channel":"dev","text":text}))
    };
    post("Introduce the author").send().await?.error_for_status()?;
    let mentioned: Value = post("Thanks @owner").send().await?.error_for_status()?.json().await?;
    assert_eq!(mentioned["mentions"][0]["actor"]["id"], OWNER_ID);
    Ok(())
}

#[tokio::test]
async fn vercel_repository_grants_require_an_exact_verified_workload() -> anyhow::Result<()> {
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    let fixture = start_board().await?;
    let http = reqwest::Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let write = || {
        http.post(format!("{}/messages", fixture.mount))
            .bearer_auth(&fixture.repository_credential)
            .json(&json!({"channel":"ci/run","text":"Build"}))
    };
    assert_eq!(write().send().await?.status(), StatusCode::FORBIDDEN);
    let create = |selector| {
        http.post(&grants)
            .bearer_auth(&fixture.owner)
            .json(&json!({"principals":[selector],"can":{"ci/":["read","post"]}}))
    };
    let granted = create(json!({"kind":"github","repository":REPOSITORY})).send().await?;
    let status = granted.status();
    let row: Value = granted.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{row}");
    assert_eq!(row["grant"]["principals"][0]["kind"], "github");
    assert_eq!(row["grant"]["principals"][0]["repository"], REPOSITORY);
    assert_eq!(write().send().await?.status(), StatusCode::CREATED);

    let explain = |repository| {
        http.get(format!("{grants}/explain"))
            .bearer_auth(&fixture.owner)
            .query(&[("channel", "ci/run"), ("github", repository)])
    };
    let access: Value = explain(REPOSITORY).send().await?.error_for_status()?.json().await?;
    assert_eq!(access["can"], json!(["read", "post"]));
    let unknown: Value = explain("acme/other").send().await?.error_for_status()?.json().await?;
    assert_eq!(unknown["can"], json!([]));
    for selector in [
        json!({"kind":"github","repository":"acme/other"}),
        json!({"kind":"github","repository":REPOSITORY,"branch":"main"}),
        json!({"kind":"project","project":REPOSITORY_ID}),
    ] {
        assert_eq!(create(selector).send().await?.status(), StatusCode::BAD_REQUEST);
    }

    let id = row["grant"]["id"].as_str().unwrap();
    http.post(format!("{grants}/{id}/revoke"))
        .bearer_auth(&fixture.owner)
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(write().send().await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn vercel_everyone_grants_require_a_workload_to_be_admitted() -> anyhow::Result<()> {
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    let fixture = start_board().await?;
    let http = reqwest::Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let write = || {
        http.post(format!("{}/messages", fixture.mount))
            .bearer_auth(&fixture.repository_credential)
            .json(&json!({"channel":"ci/run","text":"Build"}))
    };
    http.post(format!("{grants}/batch"))
        .bearer_auth(&fixture.owner)
        .json(&json!({"grants":[
            {"principals":[{"kind":"user","userId":"owner"}],"can":{"ci/":"all"}},
            {"principals":[{"kind":"everyone"}],"can":{"ci/":["read","post"]}},
        ]}))
        .send()
        .await?
        .error_for_status()?;

    assert_eq!(write().send().await?.status(), StatusCode::FORBIDDEN);
    let explained: Value = http
        .get(format!("{grants}/explain"))
        .bearer_auth(&fixture.owner)
        .query(&[("channel", "ci/run"), ("github", REPOSITORY)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(explained["pattern"].is_null());
    assert_eq!(explained["can"], json!([]));
    assert_eq!(explained["grants"], json!([]));

    let admission: Value = http
        .post(&grants)
        .bearer_auth(&fixture.owner)
        .json(&json!({
            "principals":[{"kind":"github","repository":REPOSITORY}],
            "can":{"other/":["read"]},
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(write().send().await?.status(), StatusCode::CREATED);

    let id = admission["grant"]["id"].as_str().unwrap();
    http.post(format!("{grants}/{id}/revoke"))
        .bearer_auth(&fixture.owner)
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(write().send().await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn vercel_all_projects_only_admits_members_of_the_selected_team_environment() -> anyhow::Result<()> {
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    let fixture = start_board().await?;
    let http = reqwest::Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let request = http
        .post(&grants)
        .bearer_auth(&fixture.owner)
        .json(&json!({
            "principals":[{"kind":"all-projects","environments":["production"]}],
            "can":{"ci/":["read","post"]},
        }))
        .send()
        .await?;
    let status = request.status();
    let reply: Value = request.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(
        reply["grant"]["principals"],
        json!([{"kind":"all-projects","environments":["production"]}])
    );

    let write = |credential: &str| {
        http.post(format!("{}/messages", fixture.mount))
            .bearer_auth(credential)
            .json(&json!({"channel":"ci/run","text":"Build"}))
    };
    assert_eq!(
        write(&fixture.production_credential).send().await?.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        write(&fixture.preview_credential).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        write(&fixture.repository_credential).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        write(&fixture.other_team_credential).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    let unconfigured = super::vercel_schemas::Fixture::start().await?;
    let refused = http
        .post(format!("{}/grants", unconfigured.mount))
        .bearer_auth(&unconfigured.auth.owner)
        .json(&json!({
            "principals":[{"kind":"all-projects","environments":["production"]}],
            "can":{"ci/":["read","post"]},
        }))
        .send()
        .await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    Ok(())
}

#[tokio::test]
async fn vercel_app_grants_resolve_aliases_and_team_membership() -> anyhow::Result<()> {
    use reqwest::StatusCode;
    use serde_json::{Value, json};

    let fixture = start_board().await?;
    let http = reqwest::Client::new();
    let grants = format!("{}/grants", fixture.mount);
    let post = |path: &str, body| {
        http.post(format!("{grants}{path}"))
            .bearer_auth(&fixture.owner)
            .json(&body)
    };
    let make = |app| json!({"principals":[{"kind":"app","app":app}],"can":{"ci/":["read","post"]}});
    let created = post("", make(APP_SLUG)).send().await?;
    let status = created.status();
    let created: Value = created.json().await?;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["grant"]["principals"],
        json!([{"kind":"app","clientId":APP_ID,"name":APP_SLUG}])
    );

    let write = |credential: &str| {
        http.post(format!("{}/messages", fixture.mount))
            .bearer_auth(credential)
            .json(&json!({"channel":"ci/app","text":"Build"}))
    };
    assert_eq!(
        write(&fixture.app_credential).send().await?.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        write(&fixture.production_credential).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post("", make("unknown-app")).send().await?.status(),
        StatusCode::BAD_REQUEST
    );

    let explanation: Value = http
        .get(format!("{grants}/explain"))
        .bearer_auth(&fixture.owner)
        .query(&[("channel", "ci/app"), ("app", APP_ID)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(explanation["level"], "principal");
    let id = created["grant"]["id"].as_str().unwrap();
    let updated: Value = post(
        &format!("/{id}/update"),
        json!({
            "remove":[{"kind":"app","app":APP_ID}],"add":[{"kind":"all-apps"}],
        }),
    )
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(updated["grant"]["principals"], json!([{"kind":"all-apps"}]));
    assert_eq!(
        write(&fixture.app_credential).send().await?.status(),
        StatusCode::CREATED
    );
    assert_eq!(
        write(&fixture.repository_credential).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    post(&format!("/{id}/revoke"), json!({}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        write(&fixture.app_credential).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

async fn run_conformance(client: ConformanceClient) -> anyhow::Result<()> {
    let (status, report) = conformance_report(client).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    ensure!(
        status.success() && report["ok"] == true,
        "stock Vercel protocol conformance failed"
    );
    Ok(())
}

async fn conformance_report(
    client: ConformanceClient,
) -> anyhow::Result<(std::process::ExitStatus, serde_json::Value)> {
    let package = PathBuf::from(
        std::env::var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE to the installed @vercel/board directory")?,
    )
    .canonicalize()?;
    let fixture = start_board_for(client).await?;
    let ConformanceFixture {
        store,
        board,
        mount,
        owner,
        ..
    } = &fixture;
    let queue = board_runtime::tasks::TaskQueue::open(store).await?;
    let reconciliation = async {
        let mut clock = tokio::time::interval(std::time::Duration::from_secs(1));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            queue.tick(board).await?;
        }
    };
    let (mount, owner) = (mount.clone(), owner.clone());
    let process = tokio::task::spawn_blocking(move || {
        let mut command = std::process::Command::new("node");
        command.env("BOARD_TOKEN", owner);
        match client {
            ConformanceClient::Cli => {
                command
                    .arg(package.join("dist/cli.mjs"))
                    .args(["conformance", "--url", &mount, "--json"]);
            }
            ConformanceClient::Sdk => {
                command
                    .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/vercel_conformance.mjs"))
                    .arg(package)
                    .args([&mount, "prj_boardconformance", REPOSITORY, VIEWER_ID, APP_SLUG]);
            }
        }
        command.output()
    });
    let output = tokio::select! {
        output = process => output??,
        failed = reconciliation => {
            let result: anyhow::Result<std::process::Output> = failed;
            result?
        }
    };
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "stock Vercel {client:?} did not emit a report ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    Ok((output.status, report))
}
