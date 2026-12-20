//! Disconnect against durable storage whose credential store fails partway through.
use super::*;
use recovery_tests::{body, follow_grant, http_client};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
    http: reqwest::Client,
    listeners: [tokio::task::JoinHandle<()>; 2],
    _bao: (Child, tempfile::TempDir),
    _nats: [TlsTestServer; 2],
}

async fn open(home: &Path, authority: &storage::Authority, provider: &ChatGpt) -> Result<Arc<Host>, ()> {
    let identities = identity::Identities::attested(&authority.tenant()?)?;
    let storage = storage::Storage::with(authority.clone(), identities).await?;
    Host::start_with(home.to_owned(), 8443, provider.clone(), true, Some(storage)).await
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
        let host = open(home.path(), &authority, &provider).await.unwrap();
        Self {
            home,
            authority,
            provider,
            issuer,
            vault,
            host,
            http,
            listeners: [vault_listener, issuer_listener],
            _bao: (child, files),
            _nats: [nats, restore],
        }
    }

    async fn restart(&mut self) {
        self.host.shutdown().await;
        self.host = open(self.home.path(), &self.authority, &self.provider)
            .await
            .expect("the backend starts with a half-removed connection");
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

    async fn browser(&self, kind: &str, slot: &str) -> String {
        let reply = self.post(&format!("{kind}/status"), "", &format!("slot={slot}")).await;
        assert_eq!(reply.status(), Code::OK);
        let cookie = reply.headers()[header::SET_COOKIE].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn connect_chatgpt(&self, cookie: &str, intent: &str) -> String {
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
    let cookie = demo.browser("chatgpt", "personal").await;
    let mut id = demo.connect_chatgpt(&cookie, "register").await;
    for restart in [false, true] {
        let form = format!("slot=personal&connectionId={id}");
        let destroyed = demo.destroyed();
        demo.break_vault(true);
        let failed = demo.post("chatgpt/disconnect", &cookie, &form).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        if restart {
            demo.restart().await;
        }
        // The link stays, and says that only a disconnect can follow.
        let status = demo.status("chatgpt", &cookie, "personal").await;
        assert_eq!(status["connectionId"], id);
        assert_eq!(status["requiresReconnection"], true);
        // Repeating the failure must not use up the retry.
        let failed = demo.post("chatgpt/disconnect", &cookie, &form).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        assert_eq!(demo.destroyed(), destroyed);
        demo.break_vault(false);
        let retried = demo.post("chatgpt/disconnect", &cookie, &form).await;
        assert_eq!(retried.status(), Code::NO_CONTENT, "restart {restart}");
        assert_eq!(demo.destroyed(), destroyed + 1);
        assert_eq!(demo.status("chatgpt", &cookie, "personal").await["intent"], "reconnect");
        demo.issuer.allow_reconnect();
        id = demo.connect_chatgpt(&cookie, "reconnect").await;
    }
    Box::pin(demo.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn a_half_disconnected_chatgpt_account_grants_no_access() {
    let demo = Box::pin(Demo::start()).await;
    let cookie = demo.browser("chatgpt", "personal").await;
    let id = demo.connect_chatgpt(&cookie, "register").await;
    let form = format!("slot=personal&connectionId={id}");
    demo.break_vault(true);
    let failed = demo.post("chatgpt/disconnect", &cookie, &form).await;
    assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
    demo.break_vault(false);
    let models = demo.post("chatgpt/models", &cookie, &form).await;
    assert_eq!(models.status(), Code::CONFLICT);
    let prompt = format!("{form}&model=gpt-6&prompt=hello");
    let test = demo.post("chatgpt/test", &cookie, &prompt).await;
    assert_eq!(test.status(), Code::CONFLICT);
    // No model access needed a token, so nothing refreshed it.
    demo.issuer.check(1, 0);
    let history = demo.post("chatgpt/ledger", &cookie, &form).await;
    assert_eq!(history.status(), Code::OK);
    let events = body(history).await["events"].as_array().unwrap().clone();
    assert!(events.iter().all(|event| event["event"] != "InvocationClaimed"));
    let other = demo.browser("chatgpt", "personal").await;
    let refused = demo.post("chatgpt/disconnect", &other, &form).await;
    assert_eq!(refused.status(), Code::CONFLICT);
    assert_eq!(demo.destroyed(), 0);
    Box::pin(demo.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn openrouter_disconnect_finishes_on_retry_after_the_credential_store_fails() {
    let mut demo = Box::pin(Demo::start()).await;
    let cookie = demo.browser("provider", "default").await;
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
        }
        let status = demo.status("provider", &cookie, "default").await;
        assert_eq!(status["state"], "reconnect");
        assert_eq!(status["connectionId"], id);
        let failed = demo.post("provider/disconnect", &cookie, &form(&status)).await;
        assert_eq!(failed.status(), Code::SERVICE_UNAVAILABLE);
        assert_eq!(demo.destroyed(), destroyed);
        demo.break_vault(false);
        let retried = demo.post("provider/disconnect", &cookie, &form(&status)).await;
        assert_eq!(retried.status(), Code::NO_CONTENT, "restart {restart}");
        assert_eq!(demo.destroyed(), destroyed + 1);
        id = demo.connect_openrouter(&cookie).await;
    }
    Box::pin(demo.stop()).await;
}
