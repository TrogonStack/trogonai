//! One backend runtime per durable ChatGPT connection. The slot lock serializes
//! activation, service calls, revocation and changes to the browser binding.
use super::*;
use std::time::UNIX_EPOCH;
use uuid::Uuid;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ActiveStatus {
    state: &'static str,
    connection_id: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ReconnectStatus {
    state: &'static str,
    connection_id: String,
    requires_reconnection: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkerStatus {
    workers: Vec<Value>,
    activity: Option<Vec<Value>>,
}

impl Plan {
    pub fn enrolled(&mut self, connection: Connection) {
        self.ledger = None;
        self.runtime = Slot {
            active: Some(Box::new(connection)),
            ..Default::default()
        };
    }

    pub async fn suspend(&mut self) {
        if let Some(connection) = self.runtime.active.take() {
            Box::pin(connection.shutdown()).await;
        }
    }

    // Both monotonic and absolute deadlines must leave enough time for a
    // streaming request. An executor can be replaced without rotating OAuth.
    async fn ensure(&mut self, host: &Host, link: Link, mut saved: Saved) -> Result<(), Code> {
        if let Some(connection) = &self.runtime.active {
            if connection.id != saved.id
                || !connection
                    .link
                    .as_ref()
                    .is_some_and(|current| current.revision == link.revision)
            {
                return Err(constants::DOWN);
            }
            if connection.until > Instant::now() + Duration::from_secs(90)
                && connection.service.active().await.map_err(|_| constants::DOWN)?
            {
                return Ok(());
            }
            self.suspend().await;
        }
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let registration = saved.registration(host).await.map_err(|_| constants::DOWN)?;
        let until = now().map_err(|_| constants::DOWN)? + constants::PLAN_LEASE;
        let deadline = UNIX_EPOCH + Duration::from_secs(until.try_into().map_err(|_| constants::DOWN)?);
        let auth = DurableAuth::UseChatGpt(registration, deadline);
        let mut c = Box::pin(activate(host, storage, &mut saved, auth, true, until))
            .await
            .map_err(|_| constants::DOWN)?;
        c.link = Some(link);
        self.runtime.active = Some(Box::new(c));
        Ok(())
    }

    pub async fn status(
        &self,
        host: &Host,
        storage: &Storage,
        index: usize,
        access: &sign_in::Access<'_>,
        view: &mut Slot,
        pending: bool,
    ) -> Reply {
        access.lifetime()?;
        if let Some((_, saved)) = read(storage, index).await.map_err(|_| constants::DOWN)? {
            saved.registration(host).await.map_err(|_| constants::DOWN)?;
            if saved
                .removal(host, storage)
                .await
                .map_err(|_| constants::DOWN)?
                .is_some()
            {
                return Ok(Json(ReconnectStatus {
                    state: "active",
                    connection_id: saved.id,
                    requires_reconnection: true,
                })
                .into_response());
            }
            return Ok(Json(ActiveStatus {
                state: "active",
                connection_id: saved.id,
            })
            .into_response());
        }
        view.status(host, index, true, pending).await
    }

    #[cfg(test)]
    pub fn expire_executor(&mut self) -> Result<(), Code> {
        self.runtime.active.as_mut().ok_or(Code::CONFLICT)?.until = Instant::now();
        Ok(())
    }

    #[cfg(test)]
    pub async fn expire_browser(&mut self, storage: &Storage, index: usize) -> Result<Binding, ()> {
        let (mut link, saved) = read(storage, index).await?.ok_or(())?;
        link.expire_browser(storage).await?;
        if let Some(c) = &mut self.runtime.active {
            c.link = Some(link);
        }
        Ok(saved.browser)
    }

    pub async fn browser_call(
        &mut self,
        host: &Host,
        index: usize,
        access: &sign_in::Access<'_>,
        op: &str,
        form: &Form,
    ) -> Reply {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let Some((link, saved)) = read(storage, index).await.map_err(|_| constants::DOWN)? else {
            return Ok(conflict("reconnect"));
        };
        access.lifetime()?;
        let authorized = form.get("connectionId") == Some(saved.id.as_str());
        trogon_provider_gateway::llm::telemetry::Stage::Authorize
            .start()
            .complete(authorized);
        if !authorized {
            return Ok(conflict("reconnect"));
        }
        saved.registration(host).await.map_err(|_| constants::DOWN)?;
        let removal = saved.removal(host, storage).await.map_err(|_| constants::DOWN)?;
        access.lifetime()?;
        match op {
            "workers" | "worker-access" if removal.is_some() => return Ok(conflict("reconnect")),
            "workers" => {
                form.only(&["slot", "connectionId"])?;
                let workers = permissions::workers(host, index, &saved.id, &saved.deployment).await?;
                let activity = storage.audit.recent(&saved.id).await;
                return Ok(Json(WorkerStatus { workers, activity }).into_response());
            }
            "worker-access" => {
                Box::pin(permissions::change(host, index, &saved.id, &saved.deployment, form)).await?;
                return Ok(Code::NO_CONTENT.into_response());
            }
            "ledger" => {
                form.only(&["slot", "connectionId", "cursor"])?;
                if !self.ledger.as_ref().is_some_and(|(id, _)| id == &saved.id) {
                    let (gateway, inputs) = storage.clients(index).await.map_err(|_| constants::DOWN)?;
                    self.ledger = Some((
                        saved.id.clone(),
                        ledger::Ledger::new(gateway, jetstream::new(inputs.broker), saved.ledger_start),
                    ));
                }
                let (_, ledger) = self.ledger.as_ref().ok_or(constants::DOWN)?;
                let legacy = removal.is_some_and(|removal| removal.legacy);
                return ledger.view(legacy, &saved.id, form.get("cursor")).await;
            }
            "models" | "disconnect" => form.only(&["slot", "connectionId"])?,
            "test" => form.only(&["slot", "connectionId", "model", "prompt"])?,
            _ => return Err(constants::BAD),
        }
        if removal.is_some() {
            if op != "disconnect" {
                return Ok(conflict("reconnect"));
            }
            // An attempt that failed before it closed the executor still holds it, and finishes below.
            if self.runtime.active.is_none() {
                saved.remove(host, storage, link).await?;
                self.ledger = None;
                return Ok(Code::NO_CONTENT.into_response());
            }
        } else {
            self.ensure(host, link, saved).await?;
        }
        access.lifetime()?;
        Box::pin(self.runtime.operate(op, form, true)).await
    }

    pub async fn service_call(
        &mut self,
        host: &Host,
        index: usize,
        caller: &identity::Caller,
        id: &str,
        request: Operation,
    ) -> Reply {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let (link, saved) = read(storage, index)
            .await
            .map_err(|_| constants::DOWN)?
            .ok_or(Code::FORBIDDEN)?;
        if saved.id != id {
            return Err(Code::FORBIDDEN);
        }
        caller.require_live()?;
        saved.registration(host).await.map_err(|_| constants::DOWN)?;
        let permission = async {
            if saved
                .removal(host, storage)
                .await
                .map_err(|_| constants::DOWN)?
                .is_some()
            {
                return Err(constants::DENIED);
            }
            storage
                .permissions
                .authorize(host, caller, index, id, &saved.deployment, &request)
                .await
        };
        if let Err(code) = trogon_provider_gateway::llm::telemetry::Stage::Authorize
            .start()
            .check(permission)
            .await
        {
            let _ = storage
                .audit
                .decision(Some(caller), request.name(), audit::Decision::DenyTarget(id))
                .await;
            return Err(code);
        }
        // A duplicate must not start a new executor, even after a cold restart.
        if let Operation::Responses { key, .. } = &request {
            claim(storage, caller, id, *key).await?;
        }
        self.ensure(host, link, saved).await?;
        caller.require_live()?;
        let c = self.runtime.active.as_ref().ok_or(constants::DOWN)?;
        let inference = matches!(request, Operation::Responses { .. });
        let result = match request {
            Operation::Models => c.service.models().await,
            Operation::Responses { model, body, key } => Box::pin(c.service.native_responses(&model, body, key)).await,
        };
        self.runtime.forward(result, inference).await
    }

    pub async fn pin(&self, host: &Host, index: usize) -> Result<(String, Binding), Code> {
        let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
        let (_, saved) = read(storage, index)
            .await
            .map_err(|_| constants::DOWN)?
            .ok_or(Code::CONFLICT)?;
        saved.registration(host).await.map_err(|_| constants::DOWN)?;
        if saved
            .removal(host, storage)
            .await
            .map_err(|_| constants::DOWN)?
            .is_some()
        {
            return Err(Code::CONFLICT);
        }
        Ok((saved.id, saved.deployment))
    }
}

// Claim once across executor rotations and container restarts. Never store
// prompts or responses, including when delivery is uncertain.
async fn claim(storage: &Storage, caller: &identity::Caller, connection: &str, key: Uuid) -> Result<(), Code> {
    let name = format!("agent.{}.{}.{}", caller.agent(), connection, key);
    storage
        .claims
        .create(name, bytes::Bytes::from_static(b"claimed"))
        .await
        .map(|_| ())
        .map_err(|e| match e.kind() {
            jetstream::kv::CreateErrorKind::AlreadyExists => Code::CONFLICT,
            _ => constants::DOWN,
        })
}
