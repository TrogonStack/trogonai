use std::{collections::BTreeSet, sync::Arc};

use anyhow::Context;
use board_runtime::access::Caller;
use board_server::auth::Authority;
use connectrpc::ConnectError;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use ulid::Ulid;

use super::{Gateway, Store, TestAuthority, common};

const CHANNEL: &str = "support/source";
const SIBLING: &str = "support/other-source";
const KEY: &str = "source-fixture";
const EXTERNAL: &str = "source-fixture:C0123ABC";

struct SourceAuthority(TestAuthority);

impl SourceAuthority {
    fn delegated_credential(&self) -> String {
        format!("{}-delegated", self.0.owner)
    }
}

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
        let delegated = token == self.delegated_credential();
        let mut caller = self
            .0
            .caller(store, board, if delegated { &self.0.owner } else { token }, None)
            .await?;
        caller.profile = profile.map(str::to_owned);
        if delegated {
            caller.access.delegated_cap = Some(caller.access.role_cap.clone());
            caller.can_create_board = false;
        }
        Ok(caller)
    }
}

struct Native {
    _broker: common::Server,
    server: tokio::task::AbortHandle,
    auth: Arc<SourceAuthority>,
    http: Client,
    board_url: String,
}

impl Native {
    async fn start() -> anyhow::Result<Self> {
        let broker = common::Server::start().await;
        let auth = Arc::new(SourceAuthority(TestAuthority {
            owner: Ulid::generate().to_string(),
            observer: Ulid::generate().to_string(),
        }));
        let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
        let gateway = Gateway {
            store: Store::open(broker.jetstream().await).await?,
            auth: auth.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let router = gateway.router();
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let native = Self {
            _broker: broker,
            server: server.abort_handle(),
            auth,
            http: Client::new(),
            board_url: format!("{endpoint}/v1alpha1/boards/{board}"),
        };
        native
            .mutate(
                &native.auth.0.owner,
                json!({"createName":"Source bindings"}),
                StatusCode::OK,
            )
            .await?;
        for channel in [CHANNEL, SIBLING] {
            native
                .mutate(&native.auth.0.owner, json!({"createChannel":channel}), StatusCode::OK)
                .await?;
            for (who, grantee, permissions) in [
                (
                    "owner",
                    json!({"person":"owner"}),
                    vec!["PERMISSION_READ", "PERMISSION_MANAGE"],
                ),
                (
                    "machine",
                    json!({"workload":"machine"}),
                    vec!["PERMISSION_READ", "PERMISSION_POST"],
                ),
                (
                    "observer",
                    json!({"person":"observer"}),
                    vec!["PERMISSION_READ", "PERMISSION_POST"],
                ),
            ] {
                native
                    .grant(&format!("{who}-{channel}"), channel, grantee, permissions)
                    .await?;
            }
            native
                .mutate(
                    &native.auth.0.owner,
                    json!({"setConnectorSync":{
                        "channel":channel,"workloadId":"machine","key":KEY,"enabled":true
                    }}),
                    StatusCode::OK,
                )
                .await?;
        }
        Ok(native)
    }

    fn mutation(&self, token: &str, action: Value) -> RequestBuilder {
        self.http
            .post(format!("{}:mutate", self.board_url))
            .bearer_auth(token)
            .json(&action)
    }

    async fn mutate(&self, token: &str, action: Value, expected: StatusCode) -> anyhow::Result<Value> {
        let response = self.mutation(token, action).send().await?;
        let status = response.status();
        let body: Value = response.json().await?;
        assert_eq!(status, expected, "source mutation response: {body}");
        Ok(body)
    }

    async fn grant(&self, id: &str, pattern: &str, grantee: Value, permissions: Vec<&str>) -> anyhow::Result<()> {
        self.mutate(
            &self.auth.0.owner,
            json!({"grant":{
                "id":id,"pattern":pattern,"grantee":grantee,"permissions":permissions
            }}),
            StatusCode::OK,
        )
        .await?;
        Ok(())
    }

    async fn bindings(&self, token: &str) -> anyhow::Result<Vec<Value>> {
        let value: Value = self
            .http
            .get(&self.board_url)
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(value
            .get("connectorSources")
            .map(|sources| sources.as_array().context("source array"))
            .transpose()?
            .cloned()
            .unwrap_or_default())
    }

    async fn audit(&self, token: &str) -> anyhow::Result<Vec<Value>> {
        let value: Value = self
            .http
            .post(format!("{}/events:read", self.board_url))
            .bearer_auth(token)
            .json(&json!({"filter":{"kinds":["connector.source_changed"]},"limit":10}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(value
            .get("events")
            .map(|events| events.as_array().context("audit events"))
            .transpose()?
            .cloned()
            .unwrap_or_default())
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn change(operation: &str, channel: &str, workload: &str, key: &str, external: &str) -> Value {
    let binding = json!({"channel":channel,"workloadId":workload,"key":key,"externalChannel":external});
    match operation {
        "bind" => json!({"setConnectorSource":{"bind":binding}}),
        "unbind" => json!({"setConnectorSource":{"unbind":binding}}),
        _ => panic!("fixture operation must bind or unbind"),
    }
}

#[tokio::test]
async fn native_source_bindings_are_owned_by_exact_channel_managers_and_clear_with_opt_out() -> anyhow::Result<()> {
    let native = Native::start().await?;
    let owner = &native.auth.0.owner;
    let binding = json!({"channel":CHANNEL,"workloadId":"machine","key":KEY,"externalChannel":EXTERNAL});
    native
        .mutate(owner, change("bind", CHANNEL, "machine", KEY, EXTERNAL), StatusCode::OK)
        .await?;
    native
        .mutate(owner, change("bind", CHANNEL, "machine", KEY, EXTERNAL), StatusCode::OK)
        .await?;
    assert_eq!(native.bindings(owner).await?, std::slice::from_ref(&binding));
    assert!(native.bindings(&native.auth.0.observer).await?.is_empty());
    assert!(native.bindings(&native.auth.0.machine_credential()).await?.is_empty());
    assert!(
        native
            .audit(owner)
            .await?
            .iter()
            .all(|event| event["kind"] == "connector.source_changed")
    );
    assert!(!native.audit(owner).await?.is_empty());
    assert!(native.audit(&native.auth.0.observer).await?.is_empty());
    native
        .mutate(
            owner,
            change("bind", SIBLING, "machine", KEY, EXTERNAL),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(native.bindings(owner).await?, [binding]);
    native
        .mutate(
            owner,
            json!({"setConnectorSync":{
                "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":false
            }}),
            StatusCode::OK,
        )
        .await?;
    assert!(native.bindings(owner).await?.is_empty());
    native
        .mutate(
            owner,
            json!({"setConnectorSync":{
                "channel":CHANNEL,"workloadId":"machine","key":KEY,"enabled":true
            }}),
            StatusCode::OK,
        )
        .await?;
    assert!(native.bindings(owner).await?.is_empty());
    native
        .mutate(owner, change("bind", CHANNEL, "machine", KEY, EXTERNAL), StatusCode::OK)
        .await?;
    native
        .mutate(
            owner,
            change("unbind", CHANNEL, "machine", KEY, EXTERNAL),
            StatusCode::OK,
        )
        .await?;
    assert!(native.bindings(owner).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn native_source_mutations_refuse_profiles_delegations_unverified_workloads_and_missing_exact_manage()
-> anyhow::Result<()> {
    let native = Native::start().await?;
    let action = change("bind", CHANNEL, "machine", KEY, EXTERNAL);
    native
        .mutate(&native.auth.0.owner, action.clone(), StatusCode::OK)
        .await?;
    for token in [
        native.auth.0.observer.clone(),
        native.auth.0.machine_credential(),
        native.auth.delegated_credential(),
    ] {
        native.mutate(&token, action.clone(), StatusCode::FORBIDDEN).await?;
    }
    assert_eq!(
        native
            .mutation(&native.auth.0.owner, action.clone())
            .header("board-profile", "helper")
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    native
        .grant(
            "observer-global-manage",
            "*",
            json!({"person":"observer"}),
            vec!["PERMISSION_READ", "PERMISSION_MANAGE"],
        )
        .await?;
    native
        .mutate(&native.auth.0.observer, action.clone(), StatusCode::FORBIDDEN)
        .await?;
    assert!(native.bindings(&native.auth.0.observer).await?.is_empty());
    for (channel, workload, key, external) in [
        (CHANNEL, "unknown-workload", KEY, EXTERNAL),
        (CHANNEL, "owner", KEY, EXTERNAL),
        (CHANNEL, "machine", "wrong", EXTERNAL),
        (CHANNEL, "machine", KEY, "wrong:C0123ABC"),
        (CHANNEL, "machine", KEY, "source-fixture:\0"),
        (CHANNEL, "machine", KEY, "source-fixture:"),
    ] {
        let response = native
            .mutation(&native.auth.0.owner, change("bind", channel, workload, key, external))
            .send()
            .await?;
        assert!(
            response.status().is_client_error(),
            "invalid source binding must not be accepted"
        );
    }
    native
        .grant(
            "owner-board-read-only",
            "*",
            json!({"person":"owner"}),
            vec!["PERMISSION_READ"],
        )
        .await?;
    native
        .mutate(&native.auth.0.owner, json!({"revokeGrantId":"creator"}), StatusCode::OK)
        .await?;
    native
        .mutate(&native.auth.0.owner, action, StatusCode::FORBIDDEN)
        .await?;
    Ok(())
}
