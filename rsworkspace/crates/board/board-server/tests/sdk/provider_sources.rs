use std::{collections::BTreeSet, sync::Arc};

use board_runtime::{Store, access::Caller};
use board_server::{Gateway, auth::Authority};
use connectrpc::ConnectError;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use ulid::Ulid;

use super::{TestAuthority, common};

const KEY: &str = "provider-source";
const CHANNEL: &str = "support/provider";
const EXTERNAL: &str = "provider-source:C0123ABC";
const AUTHORIZATION: &str = "x-board-connector-authorization";

struct SourceAuthority(TestAuthority);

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
        let mut caller = self.0.caller(store, board, delegated.unwrap_or(token), None).await?;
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
        let broker = common::Server::start().await;
        let auth = Arc::new(SourceAuthority(TestAuthority {
            owner: Ulid::new().to_string(),
            observer: Ulid::new().to_string(),
        }));
        let gateway = Gateway {
            store: Store::open(broker.jetstream().await).await?,
            auth: auth.clone(),
        };
        let board = format!("brd-{}", Ulid::new().to_string().to_ascii_lowercase());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let mount = format!("{origin}/compat/vercel");
        let router = gateway.router_with_vercel_reads(&board, mount.parse()?, "provider-source-fixture")?;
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
                json!({"person":"owner"}),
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
                    "id":id,"pattern":CHANNEL,"grantee":grantee,"permissions":permissions
                }}))
                .await?;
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
        assert_eq!(response.status(), StatusCode::OK);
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
    assert_eq!(ambiguous.status(), StatusCode::BAD_REQUEST);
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
