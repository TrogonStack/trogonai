//! Starting the host, its browser sessions and the HTTPS Console's routes.
use super::*;
use request::conflict;
use tracing::Instrument as _;

impl Session {
    pub fn expired(&self) -> bool {
        self.expires <= Instant::now()
            || self.slots.iter().any(|slot| {
                slot.active
                    .as_ref()
                    .and_then(|c| c.link.as_ref())
                    .is_some_and(Link::browser_expired)
            })
    }

    async fn timeout(&mut self) {
        self.expires = Instant::now();
        self.pending.take();
        for slot in &mut self.slots {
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
        let managed = if compose() {
            let storage = storage::Storage::open().await?;
            let sign_in = sign_in::SignIn::open(&format!("https://localhost:{port}"), &storage.tenant).await?;
            Some((storage, sign_in))
        } else {
            None
        };
        Self::start_with(home, port, provider, simulated, managed).await
    }

    pub async fn start_with(
        home: PathBuf,
        port: u16,
        provider: ChatGpt,
        simulated: bool,
        managed: Option<(storage::Storage, sign_in::SignIn)>,
    ) -> Result<Arc<Self>, ()> {
        let installation = installation::metadata(&home, 0, None).await?;
        let (server, store, tenant, storage, sign_in, person) = if let Some((storage, login)) = managed {
            let owner = storage
                .resource_owner(&login.operator)
                .await
                .map_err(|_| terminal::error("Console owner binding failed."))?;
            (
                None,
                storage.registrations.clone(),
                storage.tenant.clone(),
                Some(storage),
                Some(login),
                owner,
            )
        } else {
            if !cfg!(test) || !simulated {
                return Err(());
            }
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
                None,
                SubjectPrincipal::from_tokens("person", "local-owner").map_err(|_| ())?,
            )
        };
        let origin = format!("https://localhost:{port}");
        let host = Arc::new(Self {
            origin,
            home,
            installation,
            provider,
            simulated,
            tenant,
            storage,
            plans: Default::default(),
            person,
            sign_in,
            removals: Default::default(),
            store,
            attempts: Default::default(),
            sessions: Default::default(),
            _bus: server,
        });
        if let Some(storage) = &host.storage {
            let mut sessions = host.sessions.lock().await;
            for n in 2..4 {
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
            .fallback(post(receive))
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
        self.removals.close();
        self.removals.wait().await;
    }

    async fn session(
        &self,
        headers: &HeaderMap,
        plan: bool,
        issue: bool,
        access: Option<&sign_in::Access<'_>>,
    ) -> Result<(Binding, Arc<Mutex<Session>>, Option<String>), Code> {
        if plan && let Some(access) = access {
            let mut sessions = self.sessions.lock().await;
            let ttl = access.lifetime()?;
            if let Some(entry) = sessions.get(&access.binding) {
                return Ok((access.binding, entry.clone(), None));
            }
            if sessions.len() >= 64 {
                return Err(Code::TOO_MANY_REQUESTS);
            }
            let entry = Arc::new(Mutex::new(Session {
                expires: Instant::now() + ttl,
                pending: None,
                slots: Default::default(),
            }));
            sessions.insert(access.binding, entry.clone());
            return Ok((access.binding, entry, None));
        }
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

/// Both operations can remove a credential, which takes several steps. Run them
/// apart from the request, so a caller that gives up can't stop them partway.
async fn receive(host: State<Arc<Host>>, uri: Uri, headers: HeaderMap, body: axum::body::Bytes) -> Reply {
    let removes = matches!(uri.path().rsplit('/').next(), Some("disconnect" | "status"));
    let request = Box::pin(handle(host, uri, headers, body));
    if removes {
        return tokio::spawn(request.in_current_span())
            .await
            .map_err(|_| constants::DOWN)?;
    }
    request.await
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
            issuer: host.sign_in.as_ref().map(sign_in::SignIn::issuer),
        })
        .into_response());
    }
    let form = Form::parse(&body)?;
    let access = if let Some(login) = &host.sign_in {
        if matches!(
            uri.path(),
            "/auth/login" | "/auth/logout" | "/auth/callback" | "/auth/session"
        ) {
            return login.handle(&host, uri.path(), &headers, &form).await;
        }
        Some(login.authorize(&headers).await?)
    } else if cfg!(test) && host.storage.is_none() {
        None
    } else {
        return Err(Code::UNAUTHORIZED);
    };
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
    let (binding, entry, cookie) = match host.session(&headers, plan, op == "status", access.as_ref()).await {
        Ok(found) => found,
        Err(code) => {
            authentication.complete(false);
            return if code == Code::FORBIDDEN { missing() } else { Err(code) };
        }
    };
    let mut session = entry.lock().await;
    if let Some(access) = &access {
        access.lifetime()?;
    }
    let expired = session.expired();
    authentication.complete(!expired);
    if expired {
        return missing();
    }
    // Reading history must never trigger credential cleanup or a provider check.
    if !matches!(op, "ledger" | "workers" | "worker-access") {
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
        && let Some(response) = Box::pin(durable::removal_router(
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
                    access.as_ref().ok_or(Code::UNAUTHORIZED)?,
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
        "workers" | "worker-access" if plan => {
            let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
            let call = async {
                host.plans[index]
                    .lock()
                    .await
                    .browser_call(&host, index, access.as_ref().ok_or(Code::UNAUTHORIZED)?, op, &form)
                    .await
            };
            if op == "worker-access" {
                let _policy = storage.policy.write().await;
                Box::pin(call).await
            } else {
                let _policy = storage.policy.read().await;
                Box::pin(call).await
            }
        }
        _ if plan && host.storage.is_some() => {
            Box::pin(host.plans[index].lock().await.browser_call(
                &host,
                index,
                access.as_ref().ok_or(Code::UNAUTHORIZED)?,
                op,
                &form,
            ))
            .await
        }
        _ => Box::pin(session.slots[index].operate(op, &form, plan)).await,
    }
}
