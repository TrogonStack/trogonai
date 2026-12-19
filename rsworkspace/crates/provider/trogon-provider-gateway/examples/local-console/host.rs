use super::*;

pub(super) type Binding = [u8; 32];
pub(super) type Reply = Result<Response, Code>;

pub(super) struct Host {
    pub origin: String,
    pub home: PathBuf,
    pub installation: Installation,
    pub provider: ChatGpt,
    pub simulated: bool,
    pub tenant: TenantAccount,
    pub person: SubjectPrincipal,
    pub store: jetstream::kv::Store,
    pub attempts: [Arc<Mutex<()>>; 2],
    pub(super) sessions: Mutex<HashMap<Binding, Arc<Mutex<Session>>>>,
    pub storage: Option<storage::Storage>,
    pub plans: [Mutex<durable::Plan>; 2],
    _bus: Option<TlsTestServer>,
}

#[derive(Default)]
pub(super) struct Slot {
    pub active: Option<Box<Connection>>,
    pub legacy_ledger: Option<(String, ledger::Ledger)>,
    pub approval: Option<owner::Request>,
    pub error: Option<&'static str>,
}

pub(super) struct Session {
    pub expires: Instant,
    pub pending: Option<Pending>,
    pub slots: [Slot; 2],
}

impl Session {
    pub fn expired(&self) -> bool {
        self.expires <= Instant::now()
            || self.slots.iter().any(|slot| {
                slot.active
                    .as_ref()
                    .and_then(|c| c.link.as_ref())
                    .is_some_and(durable::Link::browser_expired)
            })
    }

    async fn timeout(&mut self) {
        self.expires = Instant::now();
        self.pending.take();
        for slot in &mut self.slots {
            slot.approval = None;
            slot.timeout().await;
        }
    }

    async fn expire(&mut self) {
        if let Some(p) = &self.pending
            && p.deadline <= Instant::now()
        {
            self.slots[p.index].error = Some(if p.is_plan() { "timeout" } else { "expired" });
            self.pending.take();
        }
        for slot in &mut self.slots {
            if slot.active.as_ref().is_some_and(|c| c.until <= Instant::now()) {
                slot.timeout().await;
            }
        }
    }
}

impl Host {
    pub async fn start(home: PathBuf, port: u16, provider: ChatGpt, simulated: bool) -> Result<Arc<Self>, ()> {
        let installation = auth::metadata(&home, 0, None).await?;
        let (server, store, tenant, storage) = if compose() {
            let data = storage::Storage::open().await?;
            (None, data.registrations.clone(), data.tenant.clone(), Some(data))
        } else {
            let (server, _, client) = bus().await;
            let store = jetstream::new(client)
                .create_key_value(jetstream::kv::Config {
                    bucket: "CHATGPT_REGISTRATIONS".into(),
                    ..Default::default()
                })
                .await
                .map_err(|_| ())?;
            (
                Some(server),
                store,
                TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
                None,
            )
        };
        let host = Arc::new(Self {
            origin: format!("https://localhost:{port}"),
            home,
            installation,
            provider,
            simulated,
            tenant,
            storage,
            plans: Default::default(),
            person: SubjectPrincipal::from_tokens("person", "local-owner").unwrap(),
            store,
            attempts: Default::default(),
            sessions: Default::default(),
            _bus: server,
        });
        if let Some(storage) = &host.storage {
            let mut sessions = host.sessions.lock().await;
            for n in 0..4 {
                if let Some((binding, expires, connection)) = durable::restore_browser(&host, storage, n).await? {
                    let entry = sessions.entry(binding).or_insert_with(|| {
                        Arc::new(Mutex::new(Session {
                            expires,
                            pending: None,
                            slots: Default::default(),
                        }))
                    });
                    let mut session = entry.lock().await;
                    session.expires = session.expires.min(expires);
                    session.slots[n % 2].active = connection.map(Box::new);
                }
            }
        }
        let weak = Arc::downgrade(&host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let Some(host) = weak.upgrade() else { break };
                host.reap(true).await;
            }
        });
        Ok(host)
    }

    pub async fn entries(&self) -> Vec<(Binding, Arc<Mutex<Session>>)> {
        self.sessions
            .lock()
            .await
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect()
    }

    pub async fn reap(&self, maintenance: bool) {
        for (key, entry) in self.entries().await {
            if let Ok(mut session) = entry.try_lock() {
                if session.expired() {
                    session.timeout().await;
                    self.sessions.lock().await.remove(&key);
                } else if maintenance {
                    session.expire().await;
                }
            }
        }
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .fallback(post(handle))
            .layer(DefaultBodyLimit::max(16384))
            .with_state(self.clone())
    }

    pub async fn shutdown(&self) {
        for plan in &self.plans {
            plan.lock().await.suspend().await;
        }
        let sessions = std::mem::take(&mut *self.sessions.lock().await);
        for session in sessions.into_values() {
            let mut current = session.lock().await;
            for slot in &mut current.slots {
                if let Some(c) = slot.active.take() {
                    Box::pin(c.shutdown()).await;
                }
            }
        }
    }

    async fn session(
        &self,
        headers: &HeaderMap,
        plan: bool,
        issue: bool,
    ) -> Result<(Binding, Arc<Mutex<Session>>, Option<String>), Code> {
        let kind = if plan { "plan" } else { "router" };
        let port = self.origin.rsplit_once(':').ok_or(constants::DOWN)?.1;
        let name = format!("__Host-trogonai-{kind}-{port}");
        let digest = |v: &str| -> Binding { Sha256::digest(format!("{name}={v}")).into() };
        let mut values = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|s| s.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .filter(|(n, _)| *n == name);
        let mut sessions = self.sessions.lock().await;
        if let Some((_, value)) = values.next() {
            if values.next().is_some() {
                return Err(constants::BAD);
            }
            let key = digest(value);
            if let Some(entry) = sessions.get(&key) {
                return Ok((key, entry.clone(), None));
            }
        }
        if !issue {
            return Err(Code::FORBIDDEN);
        }
        if sessions.len() >= 64 {
            return Err(Code::TOO_MANY_REQUESTS);
        }
        let id = random();
        let key = digest(&id);
        let session = Arc::new(Mutex::new(Session {
            expires: Instant::now() + constants::SESSION,
            pending: None,
            slots: Default::default(),
        }));
        sessions.insert(key, session.clone());
        Ok((
            key,
            session,
            Some(format!(
                "{name}={id}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=28800"
            )),
        ))
    }
}

pub(super) struct Form(HashMap<String, String>);
impl Form {
    pub(super) fn parse(body: &[u8]) -> Result<Self, Code> {
        let mut fields = HashMap::new();
        for (k, v) in url::form_urlencoded::parse(body) {
            if fields.insert(k.into_owned(), v.into_owned()).is_some() {
                return Err(constants::BAD);
            }
        }
        Ok(Self(fields))
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
    pub fn only(&self, keys: &[&str]) -> Result<(), Code> {
        if self.0.keys().any(|key| !keys.contains(&key.as_str())) {
            return Err(constants::BAD);
        }
        Ok(())
    }
}

pub(super) fn conflict(reason: &str) -> Response {
    (Code::CONFLICT, Json(wire::ErrorBody { error: reason })).into_response()
}

async fn handle(State(host): State<Arc<Host>>, uri: Uri, headers: HeaderMap, body: axum::body::Bytes) -> Reply {
    if uri.query().is_some() {
        return Err(constants::BAD);
    }
    if uri.path() == "/ready" {
        let i = &host.installation;
        return Ok(Json(wire::Ready {
            origin: &host.origin,
            organization: &i.organization,
            environment: &i.environment,
            display_name: &i.display_name,
        })
        .into_response());
    }
    let form = Form::parse(&body)?;
    let (kind, op) = uri
        .path()
        .strip_prefix("/auth/")
        .and_then(|p| p.split_once('/'))
        .ok_or(constants::BAD)?;
    let callback = kind == "provider" && matches!(op, "callback" | "manual");
    let plan = match kind {
        "chatgpt" if !matches!(op, "callback" | "manual") => true,
        "provider" => callback && form.get("receipt").is_some(),
        _ => return Err(constants::BAD),
    };
    if op == "status" {
        host.reap(false).await;
    }
    let missing = || {
        if plan && matches!(op, "models" | "test") {
            Ok(conflict("reconnect"))
        } else {
            Err(Code::FORBIDDEN)
        }
    };
    let authentication = trogon_provider_gateway::llm::telemetry::Stage::Authenticate.start();
    let (binding, entry, cookie) = match host.session(&headers, plan, op == "status").await {
        Ok(found) => found,
        Err(code) => {
            authentication.complete(false);
            return if code == Code::FORBIDDEN { missing() } else { Err(code) };
        }
    };
    let mut session = entry.lock().await;
    let expired = session.expired();
    authentication.complete(!expired);
    if expired {
        return missing();
    }
    // Reading history must never trigger credential cleanup or a provider check.
    if op != "ledger" {
        session.expire().await;
    }
    if callback {
        return Box::pin(auth::finish(&host, &mut session, binding, &form, op == "manual")).await;
    }
    let index = match (plan, form.get("slot")) {
        (true, Some("personal")) | (false, None | Some("default")) => 0,
        (_, Some("work")) => 1,
        _ => return Err(constants::BAD),
    };
    if !plan
        && session.slots[index].active.is_none()
        && let Some(storage) = &host.storage
        && let Some(response) = Box::pin(durable::legacy_router(
            &host,
            storage,
            index,
            binding,
            op,
            &form,
            &mut session.slots[index],
        ))
        .await?
    {
        return Ok(response);
    }
    match op {
        "status" => {
            form.only(&["slot"])?;
            let pending = session.pending.as_ref().is_some_and(|p| p.index == index);
            let mut response = if plan && let Some(storage) = &host.storage {
                Box::pin(host.plans[index].lock().await.status(
                    &host,
                    storage,
                    index,
                    binding,
                    &mut session.slots[index],
                    pending,
                ))
                .await?
            } else {
                Box::pin(session.slots[index].status(&host, index, plan, pending)).await?
            };
            if let Some(cookie) = cookie {
                response
                    .headers_mut()
                    .insert(header::SET_COOKIE, cookie.parse().map_err(|_| constants::DOWN)?);
            }
            Ok(response)
        }
        "connect" => auth::begin(&host, &mut session, binding, &form, index, plan).await,
        "cancel" => {
            form.only(&["slot"])?;
            if !session.pending.as_ref().is_some_and(|p| p.index == index) {
                return Ok(conflict("reconnect"));
            }
            session.pending.take();
            session.slots[index].error = plan.then_some("cancelled");
            Ok(Code::NO_CONTENT.into_response())
        }
        _ if plan && host.storage.is_some() => {
            Box::pin(
                host.plans[index]
                    .lock()
                    .await
                    .browser_call(&host, index, binding, op, &form),
            )
            .await
        }
        _ => Box::pin(session.slots[index].operate(op, &form, plan)).await,
    }
}
