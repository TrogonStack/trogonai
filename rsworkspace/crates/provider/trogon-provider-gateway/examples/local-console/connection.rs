use super::*;
use local_gateway_tests::{Recovery, RequestError};
use request::conflict;
use tokio_util::task::TaskTracker;

pub(super) async fn limited(mut reply: reqwest::Response, limit: usize) -> Result<Vec<u8>, ()> {
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|_| ())? {
        if bytes.len() + chunk.len() > limit {
            return Err(());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The servers of an isolated connection. Dropping a server blocks until Docker has
/// removed its container. No caller has a reason to wait for that, so dropping this,
/// in a panic too, leaves it to `removals`.
pub(super) struct Servers {
    pub(super) running: Vec<TlsTestServer>,
    removals: TaskTracker,
}

impl Servers {
    pub fn new(removals: TaskTracker) -> Self {
        Self {
            running: Vec::new(),
            removals,
        }
    }
}

impl Drop for Servers {
    fn drop(&mut self) {
        let servers = std::mem::take(&mut self.running);
        // Outside a runtime there is nothing to hand them to, and they are removed here.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            self.removals.spawn_blocking_on(move || drop(servers), &runtime);
        }
    }
}

/// The disposable services of an in-memory connection that is still being set up.
pub(super) struct Enrollment {
    id: String,
    kind: Provider,
    until: Instant,
    broker: NativeBrokerFixture,
    client: async_nats::Client,
    restore: async_nats::Client,
}

impl Enrollment {
    pub async fn start(servers: &mut Servers, tenant: &TenantAccount, provider: ChatGpt, auth: Authorization) -> Self {
        let servers = &mut servers.running;
        let id = random();
        let since = Instant::now();
        let (_, client) = bus_in(servers).await;
        let (_, restore) = bus_in(servers).await;
        let (kind, broker, lifetime) = match auth {
            Authorization::Plan(grant) => (
                Provider::ChatGpt,
                Box::pin(NativeBrokerFixture::start(
                    servers,
                    tenant.as_str(),
                    &id,
                    grant,
                    provider,
                ))
                .await,
                28800,
            ),
            Authorization::Router(key) => (
                Provider::OpenRouter,
                Box::pin(NativeBrokerFixture::start_openrouter(
                    servers,
                    tenant.as_str(),
                    &id,
                    key,
                ))
                .await,
                3600,
            ),
        };
        Self {
            id,
            kind,
            until: since + Duration::from_secs(lifetime),
            broker,
            client,
            restore,
        }
    }

    pub async fn activate(
        self,
        tenant: &TenantAccount,
        person: SubjectPrincipal,
        simulated: bool,
        servers: Servers,
    ) -> Result<Connection, ()> {
        let Self {
            id,
            kind,
            until,
            mut broker,
            client,
            restore,
        } = self;
        let js = jetstream::new(client);
        let ledger = ledger::Ledger::new(js.clone(), broker.local_history(), ledger::Positions::default());
        let service = Box::pin(Managed::start(
            js, restore, tenant, person, &id, &broker, kind, simulated,
        ))
        .await;
        let Ok(service) = service else {
            if broker.close().await.is_err() {
                terminal::error(constants::CLEANUP_FAILED);
            }
            return Err(());
        };
        let c = Connection {
            id,
            ledger,
            service,
            broker,
            until,
            link: None,
            servers: Some(servers),
        };
        if c.service.active().await != Ok(true) || kind == Provider::OpenRouter && c.verify().await != Ok(true) {
            c.stop().await;
            return Err(());
        }
        Ok(c)
    }
}

impl Connection {
    /// An in-memory connection with its own isolated broker and bus.
    pub async fn start(host: &Host, auth: Authorization) -> Result<Self, ()> {
        let tenant = host.tenant.clone();
        let person = host.person.clone();
        let provider = host.provider.clone();
        let simulated = host.simulated;
        let mut servers = Servers::new(host.removals.clone());
        tokio::spawn(async move {
            let enrollment = Box::pin(Enrollment::start(&mut servers, &tenant, provider, auth)).await;
            Box::pin(enrollment.activate(&tenant, person, simulated, servers)).await
        })
        .await
        .map_err(|_| ())?
    }

    pub async fn verify(&self) -> Result<bool, ()> {
        let reply = self.service.verify_key().await?;
        if matches!(reply.status(), Code::UNAUTHORIZED | Code::FORBIDDEN) {
            return Ok(false);
        }
        if !reply.status().is_success() {
            return Err(());
        }
        let body = Zeroizing::new(limited(reply, 65536).await?);
        let data: Value = serde_json::from_slice(&body).map_err(|_| ())?;
        data["data"]["usage"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.)
            .map(|_| true)
            .ok_or(())
    }

    pub async fn shutdown(self) {
        if self.link.is_none() {
            self.stop().await;
            return;
        }
        drop(self.service);
        self.broker.suspend().await;
    }

    pub async fn stop(self) {
        if self.service.disconnect().await.is_err() && self.link.is_some() {
            self.broker.suspend().await;
            return;
        }
        if self.close().await.is_err() {
            terminal::error(constants::CLEANUP_FAILED);
        }
    }

    async fn close(mut self) -> Result<(), ()> {
        drop(self.service);
        self.broker.close().await?;
        drop(self.servers);
        // Don't release the slot to a new enrollment while revocation is still writing.
        if let Some(link) = self.link {
            link.clear().await?;
        }
        Ok(())
    }
}

impl Slot {
    pub async fn timeout(&mut self) {
        if self.active.is_some() {
            self.expire().await;
        }
    }

    pub async fn expire(&mut self) {
        self.error = Some("expired");
        if let Some(c) = self.active.take() {
            Box::pin(c.stop()).await
        }
    }
    pub async fn status(&mut self, host: &Host, index: usize, plan: bool, pending: bool) -> Reply {
        if let Some(c) = &self.active
            && (!c.service.active().await.map_err(|_| constants::DOWN)?
                || !plan && !c.verify().await.map_err(|_| constants::DOWN)?)
        {
            if c.link.as_ref().is_some_and(Link::browser_expired) {
                return Ok(conflict("reconnect"));
            }
            self.expire().await;
        }
        let mut status = if let Some(c) = &self.active {
            serde_json::to_value(wire::State {
                state: "active",
                connection_id: Some(&c.id),
                ..Default::default()
            })
            .map_err(|_| constants::DOWN)?
        } else if pending {
            serde_json::to_value(wire::State {
                state: "pending",
                ..Default::default()
            })
            .map_err(|_| constants::DOWN)?
        } else {
            self.approval = None;
            let mut state = serde_json::to_value(wire::State {
                state: "available",
                ..Default::default()
            })
            .map_err(|_| constants::DOWN)?;
            if plan {
                match host.intent(index).await {
                    Ok(intent) => state["intent"] = Value::from(intent),
                    Err(()) => state["error"] = Value::from("registration"),
                }
            }
            if let Some(error) = self.error
                && state.get("error").is_none()
            {
                state[if plan { "error" } else { "localError" }] = Value::from(error);
            }
            state
        };
        if !plan {
            Self::router_metadata(&mut status, index);
            if let Some(c) = &self.active {
                status["revision"] = Value::from(c.service.revision().await.map_err(|_| constants::DOWN)?.to_string());
            }
        }
        Ok(Json(status).into_response())
    }

    pub fn router_metadata(status: &mut Value, index: usize) {
        status["project"] = Value::from("Local test");
        status["authorizationOrigin"] = Value::from("https://openrouter.ai");
        status["accounts"] = Value::from_iter(constants::ACCOUNTS.iter().map(wire::Account::to_value));
        status["label"] = status["accounts"][index]["label"].clone();
        status["slot"] = status["accounts"][index]["slot"].clone();
    }

    pub async fn operate(&mut self, op: &str, form: &Form, plan: bool) -> Reply {
        let Some(c) = &self.active else {
            return Ok(conflict("reconnect"));
        };
        if form.get("connectionId") != Some(c.id.as_str()) {
            return Ok(conflict("reconnect"));
        }
        if op == "ledger" {
            form.only(&["slot", "connectionId", "cursor"])?;
            if form.get("slot").is_none() || c.until <= Instant::now() {
                return Ok(conflict("reconnect"));
            }
            return tokio::time::timeout(
                Duration::from_secs(10),
                Box::pin(c.ledger.read(&c.id, form.get("cursor"))),
            )
            .await
            .map_err(|_| constants::DOWN)?;
        }
        if op == "disconnect" {
            if plan {
                form.only(&["slot", "connectionId"])?;
            } else {
                form.only(&["slot", "connectionId", "revision"])?;
                if form.get("revision")
                    != Some(
                        c.service
                            .revision()
                            .await
                            .map_err(|_| constants::DOWN)?
                            .to_string()
                            .as_str(),
                    )
                {
                    return Ok(conflict("reconnect"));
                }
            }
            c.service.disconnect().await.map_err(|()| {
                terminal::error("Unable to disconnect the provider connection.");
                constants::DOWN
            })?;
            Box::pin(self.active.take().ok_or(constants::DOWN)?.close())
                .await
                .map_err(|()| {
                    terminal::error(constants::CLEANUP_FAILED);
                    constants::DOWN
                })?;
            self.error = None;
            return Ok(Code::NO_CONTENT.into_response());
        }
        if !plan {
            return Err(constants::BAD);
        }
        let reply = match op {
            "models" => {
                form.only(&["slot", "connectionId"])?;
                c.service.models().await
            }
            "test" => {
                form.only(&["slot", "connectionId", "model", "prompt"])?;
                c.service
                    .responses(
                        form.get("model").ok_or(constants::BAD)?,
                        form.get("prompt").ok_or(constants::BAD)?,
                    )
                    .await
            }
            _ => return Err(constants::BAD),
        };
        self.forward(reply, op == "test").await
    }

    pub async fn forward(
        &mut self,
        reply: Result<reqwest::Response, local_gateway_tests::RequestError>,
        inference: bool,
    ) -> Reply {
        let reply = match reply {
            Ok(reply) => reply,
            Err(local_gateway_tests::RequestError::Unavailable) => return Err(constants::DOWN),
            Err(
                error @ (local_gateway_tests::RequestError::UpstreamUnauthorized(_)
                | local_gateway_tests::RequestError::ReconnectRequired),
            ) => {
                let mut reply = Response::builder().status(Code::UNAUTHORIZED);
                let recovery = if let RequestError::UpstreamUnauthorized(outcome) = error {
                    if inference {
                        reply = reply.header("x-trogonai-upstream", "1");
                    }
                    outcome
                } else {
                    Recovery::Reconnect
                };
                let label = match recovery {
                    Recovery::Recovered => "recovered",
                    Recovery::Unavailable => "unavailable",
                    Recovery::Rejected => "rejected",
                    Recovery::Reconnect => {
                        self.expire().await;
                        "reconnect"
                    }
                };
                return reply
                    .header("x-trogonai-recovery", label)
                    .body(axum::body::Body::empty())
                    .map_err(|_| constants::DOWN);
            }
            Err(local_gateway_tests::RequestError::Rejected(status)) => {
                return Ok((
                    Code::BAD_GATEWAY,
                    [("trogon-relay-rejected-status", status.as_str().to_owned())],
                )
                    .into_response());
            }
        };
        let status = reply.status();
        let mut response = Response::builder().status(status);
        // Only the inference client has verified the gateway's upstream marker.
        // A provider 409 must not be treated as a local connection conflict.
        if inference {
            response = response.header("x-trogonai-upstream", "1");
        }
        if let Some(content) = reply.headers().get(header::CONTENT_TYPE) {
            response = response.header(header::CONTENT_TYPE, content);
        }
        response
            .body(axum::body::Body::from_stream(reply.bytes_stream()))
            .map_err(|_| constants::DOWN)
    }
}
