//! Opt-in cross-workspace check with verified provider consent and durable custody.
use super::*;
use crate::console::oauth::tests::{pin_verified_link, reload_with_gateway};
use base64::engine::general_purpose::STANDARD;
use std::process::Stdio;
use tokio::process::{Child, Command};
use trogon_connector_control::{
    admin::{AdminContext, AdminNamespace},
    connection_control::{
        ConnectionAction, ConnectionAuthority, ConnectionAuthorizer, ConnectionControl, ConnectionControlError,
    },
    runtime::KvAdminRequests,
};
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_proto::connections::control::v1alpha1 as rpc;
use trogonai_proto::connections::types::v1alpha1::{ProjectResourceParent, connection_owner::Owner};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep local stack scenarios grouped under the local-stack test directory"
    )
)]
#[path = "local_stack_tests/board_issuer.rs"]
mod board_issuer;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep local stack scenarios grouped under the local-stack test directory"
    )
)]
#[path = "local_stack_tests/board_tests.rs"]
mod board_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep local stack scenarios grouped under the local-stack test directory"
    )
)]
#[path = "local_stack_tests/enroll_tests.rs"]
mod enroll_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep local stack scenarios grouped under the local-stack test directory"
    )
)]
#[path = "local_stack_tests/issuer.rs"]
mod issuer;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep local stack scenarios grouped under the local-stack test directory"
    )
)]
#[path = "local_stack_tests/live_tests.rs"]
mod live_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep local stack scenarios grouped under the local-stack test directory"
    )
)]
#[path = "local_stack_tests/teams_tests.rs"]
mod teams_tests;
use local_gateway_tests::bus;
use managed_broker::NativeBrokerFixture;
use trogon_secrets_service::chatgpt::ChatGpt;

pub(super) fn rotated_access() -> &'static str {
    static ROTATED: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().to_string());
    &ROTATED
}

struct ProjectOwner;

impl ConnectionAuthorizer for ProjectOwner {
    fn authorize_project(
        &self,
        _: &AdminContext,
        _: ConnectionAction,
        parent: &ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        (parent.project_id.value == "project")
            .then_some(())
            .ok_or(ConnectionControlError::PermissionDenied)
    }

    fn authorize_owner(
        &self,
        context: &AdminContext,
        _: ConnectionAction,
        authority: &ConnectionAuthority,
    ) -> Result<(), ConnectionControlError> {
        match &authority.owner.owner {
            Some(Owner::Person(owner)) if owner.principal_id.value == context.principal => Ok(()),
            _ => Err(ConnectionControlError::PermissionDenied),
        }
    }
}

fn transport() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
}

struct Web {
    process: Child,
    origin: String,
    http: reqwest::Client,
}

impl Web {
    async fn start(relay: u16, https: u16) -> Self {
        let app = std::path::PathBuf::from(SystemEnv.var_os("CARGO_MANIFEST_DIR").unwrap())
            .join("../../../../tsworkspace/apps/console");
        let mut process = Command::new("node")
            .current_dir(app)
            .arg("src/server/start-provider-integration.ts")
            .args([relay.to_string(), https.to_string()])
            .args(["--dashboard-config", "src/server/testing/dashboard.toml"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let line = lines.next_line().await.unwrap().expect("Console did not start");
        let ready: Value = serde_json::from_str(&line).unwrap();
        let origin = format!("https://localhost:{https}");
        assert_eq!(ready["origin"], origin);
        assert_eq!(ready["ready"], true);
        let leaf = STANDARD.decode(ready["certificate"].as_str().unwrap()).unwrap();
        let root = Command::new("mkcert").arg("-CAROOT").output().await.unwrap();
        assert!(root.status.success());
        let path = std::path::PathBuf::from(String::from_utf8(root.stdout).unwrap().trim()).join("rootCA.pem");
        let ca = std::fs::read(path).unwrap();
        let http = transport()
            .tls_info(true)
            .resolve("localhost", (Ipv4Addr::LOCALHOST, https).into())
            .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
            .build()
            .unwrap();
        let page = http
            .get(format!("{origin}/provider-settings?view=personal"))
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        let tls = page.extensions().get::<reqwest::tls::TlsInfo>().unwrap();
        assert!(tls.peer_certificate() == Some(leaf.as_slice()));
        assert!(
            page.text()
                .await
                .unwrap()
                .contains("name=\"trogonai-provider-backend\" content=\"relay\"")
        );
        Self { process, origin, http }
    }

    fn post(&self, path: &str, cookie: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{path}", self.origin))
            .header(header::ORIGIN, &self.origin)
            .header(header::COOKIE, cookie)
            .header(header::ACCEPT, "application/json")
    }

    async fn login(&self, issuer: &Issuer, subject: &str) -> String {
        let start = self.post("/auth/login", "other=1").send().await.unwrap();
        assert_eq!(start.status(), StatusCode::SEE_OTHER);
        let url = Url::parse(start.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let params: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
        assert_eq!(params["redirect_uri"], format!("{}/auth/callback", self.origin));
        let (jwt, jwks, _) = signed_login(issuer, &params["nonce"], subject);
        let cookie = |reply: &reqwest::Response| {
            reply.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        };
        let callback = self
            .http
            .get(format!("{}/auth/callback", self.origin))
            .query(&[
                ("state", params["state"].as_ref()),
                ("code", &KeyPair::new_user().public_key()),
            ])
            .header(header::COOKIE, cookie(&start));
        let (done, _) = issuer.answer_login(callback.send(), &jwt, jwks).await;
        let done = done.unwrap();
        assert_eq!(done.status(), StatusCode::SEE_OTHER);
        cookie(&done)
    }

    async fn status(&self, cookie: &str) -> Value {
        let result = self.post("/auth/provider/status", cookie).send().await.unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        result.json().await.unwrap()
    }

    async fn prompt(&self, cookie: &str, id: &str) -> reqwest::Response {
        self.post("/auth/provider/test", cookie)
            .form(&[
                ("slot", "default"),
                ("connectionId", id),
                ("revision", "2"),
                ("expectedModel", "gpt-6"),
                ("prompt", "ready"),
            ])
            .send()
            .await
            .unwrap()
    }

    async fn stop(mut self) {
        drop(self.process.stdin.take());
        assert!(self.process.wait().await.unwrap().success());
    }
}

#[tokio::test]
#[ignore = "requires the built Console, Node, mkcert and Docker"]
async fn disposable_console_restarts_with_the_same_managed_connection() {
    tokio::time::timeout(Duration::from_secs(150), Box::pin(exercise(false)))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires local OpenBao and Docker"]
async fn managed_openrouter_checks_only_its_own_key() {
    let stack = Box::pin(Stack::new()).await;
    let id = uuid::Uuid::new_v4().to_string();
    let key = trogon_std::SecretString::new(rotated_access()).unwrap();
    let mut servers = Vec::new();
    let broker = Box::pin(NativeBrokerFixture::start_openrouter(
        &mut servers,
        stack.tenant.as_str(),
        &id,
        key,
    ))
    .await;
    let (_restore_server, _, restore) = bus().await;
    let managed = Box::pin(local_gateway_tests::Managed::start(
        stack.js.clone(),
        restore,
        &stack.tenant,
        stack.person,
        &id,
        &broker,
        local_gateway_tests::Provider::OpenRouter,
        true,
    ))
    .await
    .unwrap();
    assert!(managed.active().await.unwrap());
    assert!(managed.models().await.is_err());
    assert!(managed.responses("gpt-6", "ready").await.is_err());
    assert_journal(&stack.js, 0, 0).await;
    let response = managed.verify_key().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["data"]["usage"], 0);
    assert_journal(&stack.js, 1, 1).await;
    let repeated = managed.verify_key().await;
    assert_journal(&stack.js, 1, 2).await;
    assert_eq!(repeated.unwrap().status(), StatusCode::OK);
    managed.disconnect().await.unwrap();
    assert!(!managed.active().await.unwrap());
    assert!(managed.verify_key().await.is_err());
    broker.stop().await;
}

#[tokio::test]
#[ignore = "explicit live ChatGPT consent, GET models only"]
async fn live_chatgpt_console_discovery() {
    assert_eq!(SystemEnv.var("TROGONAI_LIVE_CHATGPT").as_deref(), Ok("discovery"));
    tokio::time::timeout(Duration::from_secs(330), Box::pin(exercise(true)))
        .await
        .unwrap();
}

struct Stack {
    _server: TlsTestServer,
    issuer: Issuer,
    tenant: TenantAccount,
    person: SubjectPrincipal,
    nats: NatsConfig,
    js: jetstream::Context,
    client: async_nats::Client,
    bearer: zeroize::Zeroizing<String>,
}

async fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn serve(app: Router, https: u16) -> (Web, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Web::start(port, https).await, serving)
}

impl Stack {
    async fn new() -> Self {
        let issuer = Issuer::new().await;
        let tenant = tenant();
        let (server, nats, client) = bus().await;
        let js = jetstream::new(client.clone());
        let person = TenantMembership::for_oidc_subject(
            a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
            &OidcIssuerUrl::parse(issuer.issuer.as_str()).unwrap(),
            &ExternalSubject::new("owner.example").unwrap(),
        )
        .unwrap()
        .principal()
        .clone();
        let bearer = zeroize::Zeroizing::new(URL_SAFE_NO_PAD.encode(Sha256::digest(uuid::Uuid::new_v4().as_bytes())));

        Self {
            _server: server,
            issuer,
            tenant,
            person,
            nats,
            js,
            client,
            bearer,
        }
    }

    fn relay(&self) -> Relay {
        Relay {
            tenant: self.tenant.clone(),
            nats: self.nats.clone(),
        }
    }

    async fn console(&self, https: u16, port: u16) -> Console {
        let issuer = &self.issuer;
        let tenant = &self.tenant;
        let origin = format!("https://localhost:{https}");
        let (sessions, _) = tokio::join!(
            ConsoleIdentity::discover_for_tenant(&issuer.issuer, CLIENT, &origin, tenant, Some(issuer.ca.as_bytes())),
            issuer.respond(
                "GET /oidc/.well-known/openid-configuration",
                "200 OK",
                issuer.metadata()
            )
        );
        let oauth = reload_with_gateway(
            tenant,
            &self.nats,
            self.person.id().as_str(),
            port,
            &self.bearer,
            &origin,
        )
        .await;
        Console {
            origin: public_origin(&origin).unwrap(),
            sessions: sessions.unwrap(),
            oauth: Some(oauth),
        }
    }
}

async fn assert_journal(js: &jetstream::Context, routes: u64, invocations: u64) {
    let grants = js.get_stream("GRANTS").await.unwrap();
    // Only routes actually used get a preparation and activation.
    assert_eq!(grants.cached_info().state.messages, 2 * routes);
    let stream = js.get_stream("CONNECTOR_RELAY_JOURNAL").await.unwrap();
    let info = stream.cached_info();
    assert!(info.config.deny_delete && info.config.deny_purge);
    assert_eq!(info.config.storage, jetstream::stream::StorageType::File);
    // Claim, acceptance, intent and terminal outcome for each invocation.
    assert!(info.state.messages >= 4 * invocations);
}

async fn check_managed_relay(tenant: &TenantAccount, person: SubjectPrincipal, id: &str, broker: &NativeBrokerFixture) {
    let (_discovery, _, discovery_client) = bus().await;
    let js = jetstream::new(discovery_client);
    let (_restore_server, _, restore) = bus().await;
    let managed = Box::pin(local_gateway_tests::Managed::start(
        js.clone(),
        restore,
        tenant,
        person,
        id,
        broker,
        local_gateway_tests::Provider::ChatGpt,
        true,
    ))
    .await
    .unwrap();
    assert!(managed.active().await.unwrap());
    assert!(managed.verify_key().await.is_err());
    assert_journal(&js, 0, 0).await;
    let (first, second) = tokio::join!(managed.models(), managed.models());
    let catalog = first.unwrap();
    assert_eq!(second.unwrap().status(), StatusCode::OK);
    assert_journal(&js, 1, 2).await;
    assert_eq!(catalog.status(), StatusCode::OK);
    assert_eq!(catalog.json::<Value>().await.unwrap()["data"][0]["id"], "gpt-6");
    let response = managed.responses("gpt-6", "ready").await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        !response.headers().contains_key("trogon-connection-response"),
        "test prompt bypassed the LLM Gateway and returned a direct relay response"
    );
    assert_eq!(response.headers()["x-trogonai-upstream"], "1");
    assert_eq!(response.headers()["x-should-retry"], "false");
    assert!(response.text().await.unwrap().contains("response.completed"));
    let quota = managed.responses("gpt-6", "fixture-quota").await.unwrap();
    assert_eq!(quota.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(quota.headers()["x-trogonai-upstream"], "1");
    assert_eq!(
        quota.text().await.unwrap(),
        r#"{"error":{"code":"insufficient_quota","message":"private provider detail"}}"#
    );
    let rejected = managed.responses("gpt-6", "fixture-unsupported").await;
    assert!(matches!(rejected, Err(local_gateway_tests::RequestError::Rejected(status)) if status == StatusCode::OK));
    assert!(managed.active().await.unwrap());
    assert_journal(&js, 2, 5).await;
    managed.queue_model_status(503);
    let interrupted = managed.responses("gpt-6", "fixture-unauthorized").await;
    assert!(matches!(
        interrupted,
        Err(local_gateway_tests::RequestError::UpstreamUnauthorized(
            local_gateway_tests::Recovery::Unavailable
        ))
    ));
    assert!(managed.active().await.unwrap());
    assert_journal(&js, 2, 7).await;
    managed.disconnect().await.unwrap();
    assert!(!managed.active().await.unwrap());
    assert!(managed.models().await.is_err());
    assert!(managed.responses("gpt-6", "ready").await.is_err());
}

async fn exercise(live: bool) {
    let stack = Stack::new().await;
    let tenant = stack.tenant.clone();
    let person = stack.person.clone();
    let client = stack.client.clone();
    let js = stack.js.clone();
    let simulated = if live {
        None
    } else {
        Some(issuer::Provider::start().await)
    };
    let provider = match &simulated {
        Some((_, provider, _)) => provider.clone(),
        None => ChatGpt::production().unwrap(),
    };
    let (grant, slot) = Box::pin(enroll_tests::authorize(
        &stack,
        provider.clone(),
        simulated.as_ref().map(|s| s.0.as_ref()),
    ))
    .await;
    let id = pin_verified_link(&js, &tenant, &person, slot).await;
    let mut servers = Vec::new();
    let mut broker = Box::pin(NativeBrokerFixture::start(
        &mut servers,
        tenant.as_str(),
        &id,
        grant,
        provider,
    ))
    .await;
    assert_eq!(broker.generation().await, 1);
    let Some((fixture, _, provider_task)) = simulated else {
        let status = Box::pin(local_gateway_tests::probe_models(
            js,
            &tenant,
            person,
            &id,
            &broker,
            local_gateway_tests::Upstream::ChatGpt,
        ))
        .await;
        broker.stop().await;
        assert_eq!(status, 200, "ChatGPT model discovery refused");
        return;
    };
    Box::pin(check_managed_relay(&tenant, person.clone(), &id, &broker)).await;
    fixture.check(1, 2);
    let issuer = &stack.issuer;
    let mutations = js
        .create_key_value(jetstream::kv::Config {
            bucket: "ADMIN_REQUESTS".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut gateway = Box::pin(local_gateway_tests::start(
        js,
        &tenant,
        person.clone(),
        &id,
        &stack.bearer,
        &broker,
    ))
    .await;
    let control = ConnectionControl::new(
        gateway.connections.as_ref().clone(),
        ProjectOwner,
        KvAdminRequests::new(mutations),
    );
    let context = AdminContext {
        namespace: AdminNamespace::Tenant(tenant.to_string()),
        principal: person.principal_id().as_str().to_owned(),
    };
    let mut requests = client
        .subscribe(format!("{tenant}.connections.v1.{person}.ConnectionControlService.*"))
        .await
        .unwrap();
    client.flush().await.unwrap();
    let reader = tokio::spawn(async move {
        while let Some(message) = requests.next().await {
            let reply = match message.subject.rsplit('.').next() {
                Some("GetConnectionStatus") => control
                    .get_connection_status(
                        &context,
                        rpc::GetConnectionStatusRequest::decode_from_slice(&message.payload).unwrap(),
                    )
                    .await
                    .unwrap()
                    .encode_to_vec(),
                Some("Disconnect") => control
                    .disconnect(
                        &context,
                        rpc::DisconnectRequest::decode_from_slice(&message.payload).unwrap(),
                    )
                    .await
                    .unwrap()
                    .encode_to_vec(),
                _ => panic!("unexpected provider authorization request"),
            };
            client.publish(message.reply.unwrap(), reply.into()).await.unwrap();
        }
    });

    let https = free_port().await;
    let mut previous = "other=1".to_owned();
    for restart in [false, true] {
        if restart {
            broker.restart().await;
            gateway.restart().await;
        }

        let app = router(stack.console(https, gateway.port).await, stack.relay());
        let (web, serving) = serve(app, https).await;
        assert_eq!(web.prompt(&previous, &id).await.status(), StatusCode::UNAUTHORIZED);
        let owner = web.login(issuer, "owner.example").await;
        let status = web.status(&owner).await;
        assert_eq!(status["state"], "active");
        assert_eq!(status["gatewayModel"], "gpt-6");
        assert_eq!(status["connectionId"], id);
        let reply = web.prompt(&owner, &id).await;
        assert_eq!(reply.status(), StatusCode::OK);
        let answer: Value = reply.json().await.unwrap();
        assert_eq!(answer["text"], "ready");
        assert_eq!(answer["trace"]["httpStatus"], 200);
        assert_eq!(broker.generation().await, 3);
        fixture.check(1, 2);
        if restart {
            let other = web.login(issuer, "other.example").await;
            assert_eq!(web.status(&other).await["state"], "available");
            assert_eq!(web.prompt(&other, &id).await.status(), StatusCode::FORBIDDEN);
            let disconnected = web
                .post("/auth/provider/disconnect", &owner)
                .form(&[("slot", "default"), ("connectionId", id.as_str()), ("revision", "2")])
                .send()
                .await
                .unwrap();
            assert_eq!(disconnected.status(), StatusCode::NO_CONTENT);
            gateway.wait_for_disconnect().await;
            assert_eq!(web.status(&owner).await["state"], "disconnected");
            assert_eq!(web.prompt(&owner, &id).await.status(), StatusCode::CONFLICT);
        }
        previous = owner;
        web.stop().await;
        serving.abort();
        let _ = serving.await;
    }
    reader.abort();
    provider_task.abort();
    broker.stop().await;
}
