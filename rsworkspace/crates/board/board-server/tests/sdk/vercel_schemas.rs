use super::{Gateway, Protocol, Store, TestAuthority, api, common};
use anyhow::{Context, ensure};
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use trogon_std::env::{ReadEnv, SystemEnv};
use ulid::Ulid;

pub(super) fn hosting_package() -> anyhow::Result<PathBuf> {
    SystemEnv
        .var_os("BOARD_TEST_HOSTING_PACKAGE")
        .map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../tsworkspace/packages/board-hosting"),
            PathBuf::from,
        )
        .canonicalize()
        .context("build tsworkspace/packages/board-hosting or set BOARD_TEST_HOSTING_PACKAGE")
}

pub(super) struct Fixture {
    _broker: common::Server,
    server: tokio::task::AbortHandle,
    pub(super) auth: Arc<TestAuthority>,
    pub(super) endpoint: String,
    pub(super) mount: String,
    pub(super) board: String,
    pub(super) store: Store,
}

impl Fixture {
    pub(super) async fn start() -> anyhow::Result<Self> {
        Self::start_with_bindings(Default::default()).await
    }

    pub(super) async fn start_supervised() -> anyhow::Result<Self> {
        let auth = Self::authority();
        Self::start_with(auth.clone(), auth, Default::default(), None, |store| {
            store.with_supervision_writes(true).with_live_run_details(true)
        })
        .await
    }

    pub(super) async fn start_with_bindings(bindings: board_server::VercelBindings) -> anyhow::Result<Self> {
        Self::start_with_team(bindings, None).await
    }

    pub(super) async fn start_profiled() -> anyhow::Result<Self> {
        Self::start_profiled_with_bindings(Default::default()).await
    }

    pub(super) async fn start_profiled_with_bindings(bindings: board_server::VercelBindings) -> anyhow::Result<Self> {
        Self::start_with_profiled_team(bindings, None).await
    }

    pub(super) async fn start_with_team(
        bindings: board_server::VercelBindings,
        team: Option<&str>,
    ) -> anyhow::Result<Self> {
        let auth = Self::authority();
        Self::start_with(auth.clone(), auth, bindings, team, std::convert::identity).await
    }

    pub(super) async fn start_with_profiled_team(
        bindings: board_server::VercelBindings,
        team: Option<&str>,
    ) -> anyhow::Result<Self> {
        let auth = Self::authority();
        let verifier = Arc::new(super::vercel_profiles_tests::ProfileAuthority(TestAuthority {
            owner: auth.owner.clone(),
            observer: auth.observer.clone(),
        }));
        Self::start_with(auth, verifier, bindings, team, std::convert::identity).await
    }

    fn authority() -> Arc<TestAuthority> {
        Arc::new(TestAuthority {
            owner: Ulid::generate().to_string(),
            observer: Ulid::generate().to_string(),
        })
    }

    async fn start_with(
        auth: Arc<TestAuthority>,
        verifier: Arc<dyn super::Authority>,
        bindings: board_server::VercelBindings,
        team: Option<&str>,
        configure: fn(Store) -> Store,
    ) -> anyhow::Result<Self> {
        let broker = Box::pin(common::Server::start()).await;
        let gateway = Gateway {
            store: configure(Box::pin(Store::open(broker.jetstream().await)).await?),
            auth: verifier,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let mount = format!("{endpoint}/compat/vercel");
        let board = format!("brd-{}", Ulid::generate().to_string().to_ascii_lowercase());
        let store = gateway.store.clone();
        let team = team.or_else(|| (!bindings.projects.is_empty()).then_some("team_mountedconformance"));
        let router = gateway.router_with_vercel_config(&board, mount.parse()?, "test-audience", team, bindings)?;
        let serving = trogon_std::http::RpcListener::default();
        serving.publish(router);
        let server = tokio::spawn(serving.serve(listener, std::future::pending()));
        let fixture = Self {
            _broker: broker,
            server: server.abort_handle(),
            auth,
            endpoint,
            mount,
            board,
            store,
        };
        fixture
            .mutate(api::mutate_board_request::Action::CreateName("Schemas".into()))
            .await?;
        Ok(fixture)
    }

    pub(super) async fn mutate(&self, action: api::mutate_board_request::Action) -> anyhow::Result<()> {
        board_client::connect(&self.endpoint, Protocol::Connect, Some(&self.auth.owner), None)?
            .mutate_board(api::MutateBoardRequest {
                board_id: self.board.clone(),
                action: Some(action),
                ..Default::default()
            })
            .await?;
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn rejected(response: Response, status: StatusCode, code: &str) -> anyhow::Result<Value> {
    assert_eq!(response.status(), status);
    let body: Value = response.json().await?;
    assert_eq!(body["error"]["code"], code);
    assert!(body["error"]["message"].is_string());
    Ok(body)
}

#[tokio::test]
async fn vercel_schema_routes_apply_current_admission_and_strict_inputs() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let schemas = format!("{}/schemas", fixture.mount);
    let http = Client::new();
    let read = |token| http.get(&schemas).bearer_auth(token);
    let create = |token, body: Value| http.post(&schemas).bearer_auth(token).json(&body);
    rejected(
        http.get(&schemas).send().await?,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    )
    .await?;
    rejected(
        read(&fixture.auth.observer).send().await?,
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await?;
    let listed: Value = read(&fixture.auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(listed["schemas"][0]["id"], "git-commit@1");
    assert_eq!(listed["schemas"][1]["id"], "vercel-deployment@1");

    fixture
        .mutate(api::mutate_board_request::Action::Grant(Box::new(api::Grant {
            id: "observer-channel".into(),
            pattern: "develop".into(),
            grantee: buffa::MessageField::some(api::Grantee {
                target: Some(api::grantee::Target::Person("observer".into())),
                ..Default::default()
            }),
            permissions: vec![api::Permission::Manage.into(), api::Permission::Read.into()],
            ..Default::default()
        })))
        .await?;
    let channel_reader: Value = read(&fixture.auth.observer)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(channel_reader, listed);

    let read_id = |id| http.get(format!("{schemas}/{id}")).bearer_auth(&fixture.auth.owner);
    rejected(
        read_id("Sandbox@1").send().await?,
        StatusCode::BAD_REQUEST,
        "invalid_schema_id",
    )
    .await?;
    rejected(
        read_id("absent@1").send().await?,
        StatusCode::NOT_FOUND,
        "schema_not_found",
    )
    .await?;
    let built_in: Value = read_id("git-commit@1").send().await?.error_for_status()?.json().await?;
    assert_eq!(built_in["schema"], listed["schemas"][0]);
    assert_eq!(built_in["schema"]["builtIn"], true);
    assert!(built_in["schema"]["by"].is_null());
    assert!(built_in["schema"]["at"].is_null());

    let definition = json!({"name":"rollout","version":1,"description":"Rollout data","schema":{"type":"object"}});
    rejected(
        create(&fixture.auth.observer, definition.clone()).send().await?,
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await?;
    for body in [
        json!({"name":"rollout","version":1,"schema":{"type":"object"},"by":"spoof"}),
        json!({"name":"rollout","version":1,"description":null,"schema":{"type":"object"}}),
        json!({"name":"rollout","version":1,"schema":[]}),
        json!({"name":"rollout","version":100000,"schema":{"type":"object"}}),
        json!({"name":"Rollout","version":1,"schema":{"type":"object"}}),
    ] {
        rejected(
            create(&fixture.auth.owner, body).send().await?,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        )
        .await?;
    }
    rejected(
        create(
            &fixture.auth.owner,
            json!({"name":"git-commit","version":2,"schema":{"type":"object"}}),
        )
        .send()
        .await?,
        StatusCode::CONFLICT,
        "reserved_schema",
    )
    .await?;
    rejected(
        create(
            &fixture.auth.owner,
            json!({"name":"rollout","version":1,"schema":{"type":"object","properties":{"a":{"pattern":"a"}}}}),
        )
        .send()
        .await?,
        StatusCode::BAD_REQUEST,
        "invalid_schema",
    )
    .await?;

    let made: Value = create(&fixture.auth.owner, definition.clone())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(made["created"], true);
    assert_eq!(made["schema"]["by"], "owner");
    assert_eq!(made["schema"]["builtIn"], false);
    assert!(made["schema"]["at"].as_str().is_some_and(|at| at.ends_with('Z')));
    let retry: Value = create(&fixture.auth.owner, definition)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(retry["created"], false);
    assert_eq!(retry["schema"], made["schema"]);

    for (changed, expected) in [
        (
            json!({"name":"rollout","version":1,"description":"Changed","schema":{"type":"object"}}),
            "another description",
        ),
        (
            json!({"name":"rollout","version":1,"description":"Rollout data","schema":{"type":"object","required":["id"]}}),
            "another definition",
        ),
    ] {
        let response = rejected(
            create(&fixture.auth.owner, changed).send().await?,
            StatusCode::CONFLICT,
            "schema_immutable",
        )
        .await?;
        assert!(response["error"]["message"].as_str().unwrap().contains(expected));
    }

    fixture
        .mutate(api::mutate_board_request::Action::RevokeGrantId(
            "observer-channel".into(),
        ))
        .await?;
    rejected(
        read(&fixture.auth.observer).send().await?,
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board package"]
async fn stock_vercel_sdk_lists_and_registers_schemas() -> anyhow::Result<()> {
    let package = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE to the installed @vercel/board directory")?,
    )
    .canonicalize()?;
    let fixture = Fixture::start().await?;
    let mount = fixture.mount.clone();
    let auth = fixture.auth.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .args(["--input-type=module", "--eval", include_str!("vercel_schemas.mjs")])
            .arg(package)
            .env("BOARD_URL", mount)
            .env("BOARD_TOKEN", &auth.owner)
            .output()
    })
    .await??;
    ensure!(
        output.status.success(),
        "stock Vercel SDK schema checks failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).replace(&fixture.auth.owner, "[credential]")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board package"]
async fn stock_vercel_embedding_middleware_wraps_remote_handle_writes() -> anyhow::Result<()> {
    let package = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE to the installed @vercel/board directory")?,
    )
    .canonicalize()?;
    let fixture = Fixture::start().await?;
    let mount = fixture.mount.clone();
    let auth = fixture.auth.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/vercel_embedding.mjs"))
            .arg(package)
            .env("BOARD_URL", mount)
            .env("BOARD_TOKEN", &auth.owner)
            .env_remove("BOARD_PROFILE")
            .output()
    })
    .await??;
    ensure!(
        output.status.success(),
        "stock Vercel middleware fixture failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).replace(&fixture.auth.owner, "[credential]")
    );
    Ok(())
}
