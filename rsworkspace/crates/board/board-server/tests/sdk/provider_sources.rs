use std::{collections::BTreeSet, sync::Arc};

use board_domain::board::Principal;
use board_runtime::{Store, access::Caller};
use board_server::{Gateway, VercelBindings, VercelUserBinding, auth::Authority};
use connectrpc::ConnectError;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use ulid::Ulid;

use super::{TestAuthority, common};
#[path = "provider_threads.rs"]
mod thread_tests;

const KEY: &str = "provider-source";
const CHANNEL: &str = "support/provider";
const EXTERNAL: &str = "provider-source:C0123ABC";
const AUTHORIZATION: &str = "x-board-connector-authorization";

#[path = "provider_source_opaque.rs"]
mod opaque_tests;

struct SourceAuthority(TestAuthority, &'static str);

#[async_trait::async_trait]
impl Authority for SourceAuthority {
    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        self.0.assignment_ids().await
    }

    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        self.0.assignment_identity(store, board, id).await
    }

    async fn caller(
        &self,
        store: &Store,
        board: &str,
        token: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        let profiled = token.strip_suffix(".profile");
        let token = profiled.unwrap_or(token);
        let delegated = token.strip_suffix(".delegated");
        let token = delegated.unwrap_or(token);
        let workload = token.strip_suffix(".workload");
        let mut caller = self.0.caller(store, board, workload.unwrap_or(token), None).await?;
        if matches!(&caller.access.principal, Principal::Person(id) if id.as_str() == "owner") {
            caller.access.principal =
                Principal::Person(self.1.to_owned().try_into().expect("valid fixture manager identity"));
        }
        if workload.is_some() {
            caller.access.principal =
                Principal::Workload("owner".to_owned().try_into().expect("valid fixture workload"));
            caller.can_create_board = false;
        }
        caller.profile = profile
            .map(str::to_owned)
            .or_else(|| profiled.map(|_| "helper".to_owned()));
        if delegated.is_some() {
            caller.access.delegated_cap = Some(caller.access.role_cap.clone());
        }
        Ok(caller)
    }
}

struct Fixture {
    _broker: common::Server,
    server: tokio::task::AbortHandle,
    auth: Arc<SourceAuthority>,
    http: Client,
    native: String,
    mount: String,
}

impl Fixture {
    async fn start() -> anyhow::Result<Self> {
        Self::start_as("owner").await
    }

    async fn start_as(owner_id: &'static str) -> anyhow::Result<Self> {
        Self::start_with_bindings(owner_id, VercelBindings::default()).await
    }

    async fn start_with_bindings(owner_id: &'static str, bindings: VercelBindings) -> anyhow::Result<Self> {
        Self::start_with_manager_pattern(owner_id, bindings, CHANNEL).await
    }

    async fn start_with_manager_pattern(
        owner_id: &'static str,
        bindings: VercelBindings,
        manager_pattern: &str,
    ) -> anyhow::Result<Self> {
        let broker = common::Server::start().await;
        let auth = Arc::new(SourceAuthority(
            TestAuthority {
                owner: Ulid::new().to_string(),
                observer: Ulid::new().to_string(),
            },
            owner_id,
        ));
        let gateway = Gateway {
            store: Store::open(broker.jetstream().await).await?,
            auth: auth.clone(),
        };
        let board = format!("brd-{}", Ulid::new().to_string().to_ascii_lowercase());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let mount = format!("{origin}/compat/vercel");
        let router =
            gateway.router_with_vercel_config(&board, mount.parse()?, "provider-source-fixture", None, bindings)?;
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let fixture = Self {
            _broker: broker,
            server: server.abort_handle(),
            auth,
            http: Client::new(),
            native: format!("{origin}/v1/boards/{board}:mutate"),
            mount,
        };
        fixture.mutate(json!({"createName":"Provider source access"})).await?;
        fixture.mutate(json!({"createChannel":CHANNEL})).await?;
        for (id, grantee, permissions) in [
            (
                "source-owner",
                json!({"person":owner_id}),
                vec!["PERMISSION_READ", "PERMISSION_MANAGE"],
            ),
            (
                "source-worker",
                json!({"workload":"machine"}),
                vec!["PERMISSION_READ", "PERMISSION_POST"],
            ),
        ] {
            fixture
                .mutate(json!({"grant":{
                    "id":id,"pattern":if id=="source-owner" {manager_pattern}else{CHANNEL},"grantee":grantee,"permissions":permissions
                }}))
                .await?;
        }
        if manager_pattern != CHANNEL {
            fixture.mutate(json!({"grant":{"id":"source-owner-exact","pattern":CHANNEL,"grantee":{"person":owner_id},"permissions":["PERMISSION_READ","PERMISSION_MANAGE"]}})).await?;
        }
        fixture.opt_in(true).await?;
        fixture.bind(EXTERNAL).await?;
        let response = fixture
            .http
            .post(format!("{}/watchers", fixture.mount))
            .bearer_auth(fixture.auth.0.machine_credential())
            .json(&json!({"watch":{},"sync":[{"key":KEY,"platform":"slack"}]}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(fixture)
    }

    async fn mutate(&self, body: Value) -> anyhow::Result<()> {
        let response = self
            .http
            .post(&self.native)
            .bearer_auth(&self.auth.0.owner)
            .json(&body)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "fixture mutation: {body}");
        Ok(())
    }

    async fn opt_in(&self, enabled: bool) -> anyhow::Result<()> {
        self.mutate(json!({"setConnectorSync":{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":enabled
        }}))
        .await
    }

    async fn bind(&self, external: &str) -> anyhow::Result<()> {
        self.mutate(json!({"setConnectorSource":{"bind":{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,"externalChannel":external
        }}}))
        .await
    }

    fn access_as(&self, caller: &str, connector: &str, key: &str, target: &str) -> RequestBuilder {
        self.http
            .post(format!("{}/sources/{key}/access", self.mount))
            .bearer_auth(caller)
            .header(AUTHORIZATION, format!("Bearer {connector}"))
            .json(&json!({"target":target}))
    }

    fn access(&self, target: &str) -> RequestBuilder {
        self.access_as(&self.auth.0.owner, &self.auth.0.machine_credential(), KEY, target)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn source_access_proves_both_native_identities_and_current_source_admission() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let response = fixture.access(EXTERNAL).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proof: Value = response.json().await?;
    assert_eq!(proof["principal"], "owner");
    assert_eq!(proof["actor"], "owner");
    assert_eq!(proof["owner"], "machine");
    assert_eq!(proof["key"], KEY);
    assert_eq!(proof["source"], EXTERNAL);
    assert_eq!(proof["target"], EXTERNAL);
    assert_eq!(proof["channel"], CHANNEL);
    assert_eq!(
        fixture.access("provider-source:COTHER").send().await?.status(),
        StatusCode::FORBIDDEN
    );
    fixture.bind("provider-source:#support").await?;
    assert_eq!(
        fixture.access("provider-source:#support").send().await?.status(),
        StatusCode::OK
    );
    assert_eq!(
        fixture
            .access("provider-source:C0123ABC:1730000000.000001")
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    let ambiguous = fixture
        .http
        .post(&fixture.native)
        .bearer_auth(&fixture.auth.0.owner)
        .json(&json!({"setConnectorSource":{"bind":{
            "channel":CHANNEL,"workloadId":"machine","key":KEY,
            "externalChannel":"provider-source:C0123ABC:1730000000.000001"
        }}}))
        .send()
        .await?;
    assert_eq!(ambiguous.status(), StatusCode::OK);
    assert_eq!(
        fixture
            .access("provider-source:C0123ABC:1730000000.000001")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    fixture.opt_in(false).await?;
    assert_eq!(fixture.access(EXTERNAL).send().await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn source_access_refuses_equal_effective_scopes_profiles_and_wrong_connector_credentials() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    let delegated = format!("{}.delegated", fixture.auth.0.owner);
    let machine = fixture.auth.0.machine_credential();
    let delegated_machine = format!("{machine}.delegated");
    let profiled_machine = format!("{machine}.profile");
    let plain: Value = fixture
        .http
        .get(format!("{}/me", fixture.mount))
        .bearer_auth(&fixture.auth.0.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let attenuated: Value = fixture
        .http
        .get(format!("{}/me", fixture.mount))
        .bearer_auth(&delegated)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(plain["can"], attenuated["can"]);
    for request in [
        fixture.access_as(&delegated, &machine, KEY, EXTERNAL),
        fixture.access_as(&fixture.auth.0.owner, &delegated_machine, KEY, EXTERNAL),
        fixture.access_as(&fixture.auth.0.owner, &profiled_machine, KEY, EXTERNAL),
        fixture.access_as(&fixture.auth.0.observer, &machine, KEY, EXTERNAL),
        fixture.access_as(&fixture.auth.0.owner, &fixture.auth.0.owner, KEY, EXTERNAL),
        fixture.access_as(&fixture.auth.0.owner, &machine, "another-key", EXTERNAL),
        fixture.access(EXTERNAL).header("x-board-can", "*=all"),
        fixture.access(EXTERNAL).header("x-board-profile", "helper"),
    ] {
        assert_eq!(request.send().await?.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        fixture
            .access(EXTERNAL)
            .header(AUTHORIZATION, format!("Bearer {machine}"))
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        fixture
            .access(EXTERNAL)
            .header("authorization", format!("Bearer {}", fixture.auth.0.owner))
            .send()
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[tokio::test]
async fn source_access_rechecks_the_connector_grant_and_global_manager_access() -> anyhow::Result<()> {
    let connector_revoked = Fixture::start().await?;
    assert_eq!(
        connector_revoked.access(EXTERNAL).send().await?.status(),
        StatusCode::OK
    );
    connector_revoked
        .mutate(json!({"revokeGrantId":"source-worker"}))
        .await?;
    assert_eq!(
        connector_revoked.access(EXTERNAL).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    let manager_narrowed = Fixture::start().await?;
    manager_narrowed.mutate(json!({"revokeGrantId":"source-owner"})).await?;
    manager_narrowed
        .mutate(json!({"grant":{
            "id":"manager-channel-read-only","pattern":CHANNEL,"grantee":{"person":"owner"},
            "permissions":["PERMISSION_READ"]
        }}))
        .await?;
    assert_eq!(
        manager_narrowed.access(EXTERNAL).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_source_helpers_use_native_authorization_before_provider_callbacks() -> anyhow::Result<()> {
    run_stock_source_helpers(Fixture::start_as("vercel:user:provider-manager").await?).await
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_source_helpers_project_a_configured_user_without_changing_the_native_identity() -> anyhow::Result<()> {
    let fixture = Fixture::start_with_bindings(
        "owner",
        VercelBindings {
            users: vec![VercelUserBinding {
                user_id: "provider-manager".into(),
                email: None,
                principal_id: "owner".into(),
            }],
            ..Default::default()
        },
    )
    .await?;
    run_stock_source_helpers(fixture).await
}

#[tokio::test]
async fn configured_user_aliases_keep_message_views_and_native_storage_consistent() -> anyhow::Result<()> {
    let fixture = Fixture::start_with_bindings(
        "owner",
        VercelBindings {
            users: vec![VercelUserBinding {
                user_id: "provider-manager".into(),
                email: None,
                principal_id: "owner".into(),
            }],
            ..Default::default()
        },
    )
    .await?;
    fixture.mutate(json!({"grant":{
        "id":"alias-writer", "pattern":CHANNEL, "grantee":{"person":"owner"},
        "permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_LABEL","PERMISSION_REACT","PERMISSION_MANAGE"]
    }})).await?;
    let mut ids = Vec::new();
    for profile in [None, Some("helper")] {
        let mut request = fixture
            .http
            .post(format!("{}/messages", fixture.mount))
            .bearer_auth(&fixture.auth.0.owner)
            .json(&json!({"channel":CHANNEL,"text":"Bound identity"}));
        if let Some(profile) = profile {
            request = request.header("x-board-profile", profile);
        }
        let created: Value = request.send().await?.error_for_status()?.json().await?;
        let id = created["message"]["id"].as_str().unwrap().to_owned();
        let native: Value = fixture
            .http
            .get(format!(
                "{}/threads/{id}",
                fixture.native.strip_suffix(":mutate").unwrap()
            ))
            .bearer_auth(&fixture.auth.0.owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let native_actor = profile.map_or_else(|| "owner".to_owned(), |profile| format!("owner+{profile}"));
        assert_eq!(native["messages"][0]["author"], native_actor);
        let actor = profile.map_or_else(
            || "vercel:user:provider-manager".to_owned(),
            |profile| format!("vercel:user:provider-manager+{profile}"),
        );
        assert_eq!(created["message"]["by"]["actor"], actor);
        assert_eq!(created["message"]["by"]["principal"], "vercel:user:provider-manager");
        let read: Value = fixture
            .http
            .get(format!("{}/messages/{id}", fixture.mount))
            .bearer_auth(&fixture.auth.0.owner)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(read["message"]["by"]["actor"], actor);
        ids.push((id, actor));
    }
    let timeline: Value = fixture
        .http
        .get(format!("{}/messages", fixture.mount))
        .bearer_auth(&fixture.auth.0.owner)
        .query(&[("channel", CHANNEL)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    for (id, actor) in &ids {
        let message = timeline["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["id"] == *id)
            .unwrap();
        assert_eq!(message["by"]["actor"], *actor);
    }
    let actors: Value = fixture
        .http
        .get(format!("{}/actors", fixture.mount))
        .bearer_auth(&fixture.auth.0.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    for (_, actor) in ids {
        assert!(
            actors["actors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|found| found["id"] == actor)
        );
    }
    let workload: Value = fixture
        .http
        .get(format!("{}/me", fixture.mount))
        .bearer_auth(format!("{}.workload", fixture.auth.0.owner))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(workload["principal"], "owner");
    assert_eq!(workload["kind"], "deployment");
    fixture
        .mutate(json!({"grant":{
            "id":"alias-workload-writer", "pattern":CHANNEL, "grantee":{"workload":"owner"},
            "permissions":["PERMISSION_READ","PERMISSION_POST"]
        }}))
        .await?;
    let workload_message: Value = fixture
        .http
        .post(format!("{}/messages", fixture.mount))
        .bearer_auth(format!("{}.workload", fixture.auth.0.owner))
        .json(&json!({"channel":CHANNEL,"text":"Workload keeps its native identity"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(workload_message["message"]["by"]["actor"], "owner");
    assert_eq!(workload_message["message"]["author"]["kind"], "deployment");
    Ok(())
}

#[tokio::test]
async fn configured_actor_directory_keeps_a_same_id_workload_distinct_from_its_person_viewer() -> anyhow::Result<()> {
    let fixture = Fixture::start_with_bindings(
        "owner",
        VercelBindings {
            users: vec![VercelUserBinding {
                user_id: "provider-manager".into(),
                email: None,
                principal_id: "owner".into(),
            }],
            ..Default::default()
        },
    )
    .await?;
    for (id, grantee) in [
        ("directory-person", json!({"person":"owner"})),
        ("directory-workload", json!({"workload":"owner"})),
    ] {
        fixture
            .mutate(json!({"grant":{
                "id":id,"pattern":CHANNEL,"grantee":grantee,
                "permissions":["PERMISSION_READ","PERMISSION_POST"]
            }}))
            .await?;
    }
    for token in [
        fixture.auth.0.owner.clone(),
        format!("{}.workload", fixture.auth.0.owner),
    ] {
        fixture
            .http
            .post(format!("{}/messages", fixture.mount))
            .bearer_auth(token)
            .json(&json!({"channel":CHANNEL,"text":"Typed directory identity"}))
            .send()
            .await?
            .error_for_status()?;
    }
    let directory: Value = fixture
        .http
        .get(format!("{}/actors", fixture.mount))
        .bearer_auth(&fixture.auth.0.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let actors = directory["actors"].as_array().unwrap();
    assert!(
        actors
            .iter()
            .any(|actor| actor["id"] == "owner" && actor["kind"] == "deployment"),
        "a known workload observation must not become the person viewer"
    );
    assert!(
        actors
            .iter()
            .any(|actor| actor["id"] == "vercel:user:provider-manager" && actor["kind"] == "person")
    );
    Ok(())
}

async fn run_stock_source_helpers(fixture: Fixture) -> anyhow::Result<()> {
    use std::{path::PathBuf, time::Duration};

    use anyhow::{Context, ensure};
    use trogon_std::env::{ReadEnv, SystemEnv};

    let hosting = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_HOSTING_PACKAGE")
            .context("set BOARD_TEST_HOSTING_PACKAGE")?,
    );
    let package = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE")?,
    );
    fixture.bind("provider-source:#support").await?;
    fixture
        .http
        .post(format!("{}/watchers", fixture.mount))
        .bearer_auth(fixture.auth.0.machine_credential())
        .json(&json!({"watch":{},"sync":[]}))
        .send()
        .await?
        .error_for_status()?;
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new("node")
            .args([
                "--input-type=module",
                "--eval",
                include_str!("provider_sources_backend.mjs"),
            ])
            .arg(hosting)
            .arg(package)
            .env("BOARD_PROVIDER_TEST_URL", &fixture.mount)
            .env("BOARD_PROVIDER_TEST_MUTATE", &fixture.native)
            .env("BOARD_PROVIDER_TEST_MANAGER", &fixture.auth.0.owner)
            .env("BOARD_PROVIDER_TEST_NATIVE_USER", fixture.auth.1)
            .env("BOARD_PROVIDER_TEST_CONNECTOR", fixture.auth.0.machine_credential())
            .env_remove("BOARD_URL")
            .env_remove("BOARD_TOKEN")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("stock source helper fixture timed out")??;
    let stderr = String::from_utf8_lossy(&output.stderr)
        .replace(&fixture.auth.0.machine_credential(), "[credential]")
        .replace(&fixture.auth.0.owner, "[credential]")
        .replace(&fixture.auth.0.observer, "[credential]");
    ensure!(output.status.success(), "stock source helper fixture failed: {stderr}");
    Ok(())
}
