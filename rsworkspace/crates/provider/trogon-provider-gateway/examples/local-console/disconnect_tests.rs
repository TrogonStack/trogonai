//! Disconnect against durable storage whose credential store fails partway through.
use super::*;
use recovery_tests::{body, follow_grant, http_client};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[path = "../../src/console/oidc/tests/issuer.rs"]
mod login;

/// Forwards to OpenBao, except that it refuses to destroy a secret while `broken`.
struct Vault {
    address: String,
    broken: AtomicBool,
    destroyed: AtomicUsize,
    http: reqwest::Client,
}

async fn forward(
    State(vault): State<Arc<Vault>>,
    method: axum::http::Method,
    uri: Uri,
    mut headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let destroys = uri.path().contains("/destroy/");
    if destroys && vault.broken.load(Ordering::SeqCst) {
        return Code::SERVICE_UNAVAILABLE.into_response();
    }
    headers.remove(header::HOST);
    let reply = vault
        .http
        .request(method, format!("{}{uri}", vault.address))
        .headers(headers)
        .body(body)
        .send()
        .await
        .unwrap();
    let status = reply.status();
    let body = reply.bytes().await.unwrap();
    if destroys && status.is_success() {
        vault.destroyed.fetch_add(1, Ordering::SeqCst);
    }
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

struct Demo {
    home: tempfile::TempDir,
    authority: storage::Authority,
    provider: ChatGpt,
    issuer: Arc<issuer::Provider>,
    vault: Arc<Vault>,
    host: Arc<Host>,
    login: login::Issuer,
    operator: String,
    http: reqwest::Client,
    listeners: [tokio::task::JoinHandle<()>; 2],
    _bao: (Child, tempfile::TempDir),
    _nats: [TlsTestServer; 2],
}

async fn open(
    home: &Path,
    authority: &storage::Authority,
    provider: &ChatGpt,
    issuer: &login::Issuer,
) -> Result<(Arc<Host>, String), ()> {
    let identities = identity::Identities::attested(&authority.tenant()?)?;
    let storage = storage::Storage::with(authority.clone(), identities).await?;
    let owner = "demo-operator";
    let (identity, headers) = issuer.operator(&storage.tenant, owner).await;
    let sign_in = sign_in::SignIn::for_test(&storage.tenant, owner, identity)?;
    let operator = headers[header::COOKIE].to_str().unwrap().to_owned();
    let host = Host::start_with(home.to_owned(), 8443, provider.clone(), true, Some((storage, sign_in))).await?;
    Ok((host, operator))
}

impl Demo {
    async fn start() -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let http = http_client();
        let (child, files, bao) = managed_broker::local_openbao().await;
        let vault = Arc::new(Vault {
            address: bao.address.clone(),
            broken: AtomicBool::new(false),
            destroyed: AtomicUsize::new(0),
            http: http.clone(),
        });
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let openbao = format!("http://{}", proxy.local_addr().unwrap());
        let router = Router::new().fallback(forward).with_state(vault.clone());
        let vault_listener = tokio::spawn(async move { axum::serve(proxy, router).await.unwrap() });

        let authority = |endpoints| {
            storage::Authority::new(
                SecretString::new("disconnect-test-seed").unwrap(),
                SecretString::new(bao.admin.as_str()).unwrap(),
                endpoints,
            )
        };
        let accounts = authority(storage::Endpoints::default());
        let server = async |name| {
            let config = format!(
                "jetstream {{store_dir: \"/data\"}}\n{}",
                accounts.accounts(name).unwrap()
            );
            TlsTestServer::start_with_configuration(&config).await
        };
        let (nats, restore) = tokio::join!(server("nats"), server("restore"));
        // Each server has a CA of its own.
        let home = tempfile::Builder::new().prefix("recovery").tempdir_in("/tmp").unwrap();
        let ca = home.path().join("nats-ca.pem");
        let pem = [nats.ca(), restore.ca()].map(|path| std::fs::read_to_string(path).unwrap());
        std::fs::write(&ca, pem.join("\n")).unwrap();
        let authority = authority(storage::Endpoints {
            nats: nats.address().to_owned(),
            restore: restore.address().to_owned(),
            openbao,
            ca: Some(ca),
        });
        let (issuer, provider, issuer_listener) = issuer::Provider::start().await;
        let login = login::Issuer::new().await;
        let (host, operator) = open(home.path(), &authority, &provider, &login).await.unwrap();
        Self {
            home,
            authority,
            provider,
            issuer,
            vault,
            host,
            login,
            operator,
            http,
            listeners: [vault_listener, issuer_listener],
            _bao: (child, files),
            _nats: [nats, restore],
        }
    }

    async fn restart(&mut self) {
        self.host.shutdown().await;
        let (host, operator) = open(self.home.path(), &self.authority, &self.provider, &self.login)
            .await
            .expect("the backend starts with a half-removed connection");
        self.host = host;
        let previous = std::mem::replace(&mut self.operator, operator);
        assert_eq!(self.post("session", &previous, "").await.status(), Code::UNAUTHORIZED);
    }

    async fn post(&self, path: &str, cookie: &str, form: &str) -> Response {
        let request = Request::post(format!("/auth/{path}"))
            .header(header::COOKIE, cookie)
            .body(Body::from(form.to_owned()))
            .unwrap();
        self.host.router().oneshot(request).await.unwrap()
    }

    async fn status(&self, kind: &str, cookie: &str, slot: &str) -> Value {
        let reply = self
            .post(&format!("{kind}/status"), cookie, &format!("slot={slot}"))
            .await;
        assert_eq!(reply.status(), Code::OK);
        body(reply).await
    }

    async fn router_binding(&self) -> String {
        let reply = self.post("provider/status", &self.operator, "slot=default").await;
        assert_eq!(reply.status(), Code::OK);
        let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn connect_chatgpt(&self, intent: &str) -> String {
        let cookie = &self.operator;
        let form = format!("slot=personal&intent={intent}&deployment=trogonai.local");
        let reply = self.post("chatgpt/connect", cookie, &form).await;
        assert_eq!(reply.status(), Code::SEE_OTHER);
        let url = follow_grant(&self.http, &reply).await;
        let reply = self.post("provider/callback", cookie, url.query().unwrap()).await;
        assert_eq!(reply.status(), Code::SEE_OTHER);
        self.connected("chatgpt", cookie, "personal").await
    }

    async fn connect_openrouter(&self, cookie: &str) -> String {
        let reply = self.post("provider/connect", cookie, "slot=default").await;
        assert_eq!(reply.status(), Code::SEE_OTHER);
        let url = Url::parse(reply.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(name, _)| name == "state").unwrap().1;
        let form = format!("state={state}&code=simulated");
        let reply = self.post("provider/callback", cookie, &form).await;
        assert_eq!(reply.status(), Code::SEE_OTHER);
        self.connected("provider", cookie, "default").await
    }

    async fn connected(&self, kind: &str, cookie: &str, slot: &str) -> String {
        let status = self.status(kind, cookie, slot).await;
        assert_eq!(status["state"], "active");
        assert!(status.get("requiresReconnection").is_none());
        status["connectionId"].as_str().unwrap().to_owned()
    }

    fn break_vault(&self, broken: bool) {
        self.vault.broken.store(broken, Ordering::SeqCst);
    }

    async fn expire_openrouter(&self) {
        let storage = self.host.storage.as_ref().unwrap();
        for (_, entry) in self.host.entries().await {
            let mut session = entry.lock().await;
            for slot in &mut session.slots {
                if let Some(c) = &mut slot.active {
                    let mut link = c.link.take().expect("active connection has a durable link");
                    link.expire(storage).await.unwrap();
                    c.link = Some(link);
                    c.until = Instant::now();
                }
            }
        }
    }

    fn destroyed(&self) -> usize {
        self.vault.destroyed.load(Ordering::SeqCst)
    }

    async fn stop(self) {
        self.host.shutdown().await;
        for listener in self.listeners {
            listener.abort();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn chatgpt_disconnect_finishes_on_retry_after_the_credential_store_fails() {
    let mut demo = Box::pin(Demo::start()).await;
    let ready = Request::post("/ready").body(Body::empty()).unwrap();
    let metadata = body(demo.host.router().oneshot(ready).await.unwrap()).await;
    assert_eq!(metadata["issuer"], demo.host.sign_in.as_ref().unwrap().issuer());
    let mut id = demo.connect_chatgpt("register").await;
    for restart in [false, true] {
        let form = format!("slot=personal&connectionId={id}");
        let destroyed = demo.destroyed();
        demo.break_vault(true);
        let failed = demo.post("chatgpt/disconnect", &demo.operator, &form).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        if restart {
            let storage = demo.host.storage.as_ref().unwrap();
            demo.host.plans[0]
                .lock()
                .await
                .expire_browser(storage, 0)
                .await
                .unwrap();
            demo.restart().await;
        }
        // The link stays, and says that only a disconnect can follow.
        let status = demo.status("chatgpt", &demo.operator, "personal").await;
        assert_eq!(status["connectionId"], id);
        assert_eq!(status["requiresReconnection"], true);
        // Repeating the failure must not use up the retry.
        let failed = demo.post("chatgpt/disconnect", &demo.operator, &form).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        assert_eq!(demo.destroyed(), destroyed);
        demo.break_vault(false);
        let retried = demo.post("chatgpt/disconnect", &demo.operator, &form).await;
        assert_eq!(retried.status(), Code::NO_CONTENT, "restart {restart}");
        assert_eq!(demo.destroyed(), destroyed + 1);
        assert_eq!(
            demo.status("chatgpt", &demo.operator, "personal").await["intent"],
            "reconnect"
        );
        demo.issuer.allow_reconnect();
        id = demo.connect_chatgpt("reconnect").await;
    }
    Box::pin(demo.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn a_half_disconnected_chatgpt_account_grants_no_access() {
    let demo = Box::pin(Demo::start()).await;
    let id = demo.connect_chatgpt("register").await;
    let form = format!("slot=personal&connectionId={id}");
    demo.break_vault(true);
    let failed = demo.post("chatgpt/disconnect", &demo.operator, &form).await;
    assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
    demo.break_vault(false);
    let models = demo.post("chatgpt/models", &demo.operator, &form).await;
    assert_eq!(models.status(), Code::CONFLICT);
    let prompt = format!("{form}&model=gpt-6&prompt=hello");
    let test = demo.post("chatgpt/test", &demo.operator, &prompt).await;
    assert_eq!(test.status(), Code::CONFLICT);
    // No model access needed a token, so nothing refreshed it.
    demo.issuer.check(1, 0);
    let history = demo.post("chatgpt/ledger", &demo.operator, &form).await;
    assert_eq!(history.status(), Code::OK);
    let events = body(history).await["events"].as_array().unwrap().clone();
    assert!(events.iter().all(|event| event["event"] != "InvocationClaimed"));
    for op in ["chatgpt/workers", "chatgpt/worker-access"] {
        assert_eq!(demo.post(op, &demo.operator, &form).await.status(), Code::CONFLICT);
    }
    let pin = demo.host.plans[0].lock().await.pin(&demo.host, 0).await;
    assert!(matches!(pin, Err(Code::CONFLICT)));
    let refused = demo.post("chatgpt/disconnect", "", &form).await;
    assert_eq!(refused.status(), Code::UNAUTHORIZED);
    assert_eq!(demo.destroyed(), 0);
    Box::pin(demo.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn openrouter_disconnect_finishes_on_retry_after_the_credential_store_fails() {
    let mut demo = Box::pin(Demo::start()).await;
    let binding = demo.router_binding().await;
    let mut cookie = format!("{}; {binding}", demo.operator);
    let mut id = demo.connect_openrouter(&cookie).await;
    for restart in [false, true] {
        let form = |status: &Value| {
            let revision = status["revision"].as_str().unwrap();
            format!("slot=default&connectionId={id}&revision={revision}")
        };
        let destroyed = demo.destroyed();
        let active = demo.status("provider", &cookie, "default").await;
        demo.break_vault(true);
        let failed = demo.post("provider/disconnect", &cookie, &form(&active)).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        if restart {
            demo.restart().await;
            cookie = format!("{}; {binding}", demo.operator);
        }
        let status = demo.status("provider", &cookie, "default").await;
        assert_eq!(status["state"], "reconnect");
        assert_eq!(status["connectionId"], id);
        let failed = demo.post("provider/disconnect", &cookie, &form(&status)).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        assert_eq!(demo.destroyed(), destroyed);
        demo.break_vault(false);
        let refused = demo.post("provider/connect", &cookie, "slot=default").await;
        assert_eq!(refused.status(), Code::CONFLICT);
        assert_eq!(demo.destroyed(), destroyed);
        let retried = demo.post("provider/disconnect", &cookie, &form(&status)).await;
        assert_eq!(retried.status(), Code::NO_CONTENT, "restart {restart}");
        assert_eq!(demo.destroyed(), destroyed + 1);
        id = demo.connect_openrouter(&cookie).await;
    }
    Box::pin(demo.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn openrouter_cleanup_at_expiry_finishes_on_connect_and_survives_restart() {
    let mut demo = Box::pin(Demo::start()).await;
    let mut binding = demo.router_binding().await;
    let mut cookie = format!("{}; {binding}", demo.operator);
    let mut id = demo.connect_openrouter(&cookie).await;
    for (restart, finish_on_restart, disconnect_after_expiry) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let destroyed = demo.destroyed();
        demo.break_vault(true);
        demo.expire_openrouter().await;
        // Expiry tries to remove the connection, but the store refuses the delete.
        let status = demo.status("provider", &cookie, "default").await;
        assert_eq!(status["state"], "reconnect");
        assert_eq!(status["connectionId"], id);
        assert_eq!(demo.destroyed(), destroyed);
        if restart {
            if finish_on_restart {
                demo.break_vault(false);
            }
            demo.restart().await;
            if finish_on_restart {
                assert_eq!(demo.destroyed(), destroyed + 1);
                binding = demo.router_binding().await;
                cookie = format!("{}; {binding}", demo.operator);
                let next = demo.connect_openrouter(&cookie).await;
                assert_eq!(demo.destroyed(), destroyed + 1);
                assert_ne!(next, id);
                id = next;
                continue;
            }
            cookie = format!("{}; {binding}", demo.operator);
            let status = demo.status("provider", &cookie, "default").await;
            assert_eq!(status["state"], "reconnect");
            assert_eq!(status["connectionId"], id);
            assert_eq!(demo.destroyed(), destroyed);
        }
        demo.break_vault(false);
        if disconnect_after_expiry {
            let status = demo.status("provider", &cookie, "default").await;
            let revision = status["revision"].as_str().unwrap();
            let form = format!("slot=default&connectionId={id}&revision={revision}");
            let reply = demo.post("provider/disconnect", &cookie, &form).await;
            assert_eq!(reply.status(), Code::NO_CONTENT);
            assert_eq!(demo.destroyed(), destroyed + 1);
            id = demo.connect_openrouter(&cookie).await;
        } else {
            let next = demo.connect_openrouter(&cookie).await;
            assert_eq!(demo.destroyed(), destroyed + 1, "restart {restart}");
            assert_ne!(next, id);
            id = next;
        }
    }
    Box::pin(demo.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn openrouter_expired_connect_clears_the_removal_ledger() {
    let demo = Box::pin(Demo::start()).await;
    let binding = demo.router_binding().await;
    let cookie = format!("{}; {binding}", demo.operator);
    let id = demo.connect_openrouter(&cookie).await;
    let active = demo.status("provider", &cookie, "default").await;
    let revision = active["revision"].as_str().unwrap();
    demo.break_vault(true);
    let form = format!("slot=default&connectionId={id}&revision={revision}");
    let failed = demo.post("provider/disconnect", &cookie, &form).await;
    assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
    let status = demo.status("provider", &cookie, "default").await;
    assert_eq!(status["state"], "reconnect");
    let ledger = demo
        .post("provider/ledger", &cookie, &format!("slot=default&connectionId={id}"))
        .await;
    assert_eq!(ledger.status(), Code::OK);
    let mut populated = false;
    for (_, entry) in demo.host.entries().await {
        let session = entry.lock().await;
        populated |= session.slots.iter().any(|slot| slot.removal_ledger.is_some());
    }
    assert!(populated);
    let storage = demo.host.storage.as_ref().unwrap();
    durable::expire_slot(storage, 2).await.unwrap();
    let failed = demo.post("provider/connect", &cookie, "slot=default").await;
    assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
    for (_, entry) in demo.host.entries().await {
        let session = entry.lock().await;
        assert!(session.slots.iter().all(|slot| slot.removal_ledger.is_none()));
    }
    demo.break_vault(false);
    let next = demo.connect_openrouter(&cookie).await;
    assert_ne!(next, id);
    assert_eq!(demo.destroyed(), 1);
    for (_, entry) in demo.host.entries().await {
        let session = entry.lock().await;
        assert!(session.slots.iter().all(|slot| slot.removal_ledger.is_none()));
    }
    Box::pin(demo.stop()).await;
}
